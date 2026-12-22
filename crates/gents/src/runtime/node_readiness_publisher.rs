use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use gents_protocol::node_readiness::{ProcessAction, ProcessTransitionRefused};
use gents_protocol::row::{
    project_node_readiness_source, AgentReadinessSourceEntry, AgentReadinessUnavailableReason,
    NodeReadinessProcessState, NodeReadinessSnapshot,
};

use nuclei::sync::CancellationToken;
use nuclei::sync::{mpsc, oneshot, watch};

use crate::runtime::agent::ProcessLifecycleState;
use gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use gents_store::graphql::escape_graphql_string;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentAdmissionObservation {
    process_state: NodeReadinessProcessState,
    source_generation: u64,
    demotions: BTreeMap<String, String>,
}

impl AgentAdmissionObservation {
    pub(crate) fn process_state(&self) -> NodeReadinessProcessState {
        self.process_state
    }

    pub(crate) fn demotion_reason(&self, agent_did: &str) -> Option<&str> {
        self.demotions.get(agent_did).map(String::as_str)
    }

    pub(crate) fn source_generation(&self) -> u64 {
        self.source_generation
    }

    pub(crate) fn demotions(&self) -> &BTreeMap<String, String> {
        &self.demotions
    }
}

impl Default for AgentAdmissionObservation {
    fn default() -> Self {
        Self {
            process_state: NodeReadinessProcessState::Uninitialized,
            source_generation: 0,
            demotions: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct NodeReadinessPublisherHandle {
    commands: mpsc::Sender<Command>,
    observation: watch::Receiver<AgentAdmissionObservation>,
    cancel: CancellationToken,
    command_timeout: Option<Duration>,
}

pub(crate) struct NodeReadinessPublisherOwner {
    commands: mpsc::Sender<Command>,
    cancel: CancellationToken,
    close_timeout: Option<Duration>,
    task: nuclei::Task<Result<()>>,
}

const MAX_PERSIST_ATTEMPTS: usize = 5;
const MIN_PERSIST_ATTEMPT_TIMEOUT_MS: u64 = 250;
const MIN_PERSIST_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(MIN_PERSIST_ATTEMPT_TIMEOUT_MS);
const PRODUCTION_PERSIST_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);
const PRODUCTION_RETRY_DELAY: Duration = Duration::from_secs(1);
/// Longest wait between the publisher's own attempts to write a router failure
/// whose write failed. The wait starts at the retry delay and doubles.
const ROUTER_FAILED_RETRY_MAX_DELAY: Duration = Duration::from_secs(30);

pub(crate) const PRODUCTION_COMMAND_TIMEOUT: Duration = Duration::from_millis(
    (PRODUCTION_PERSIST_ATTEMPT_TIMEOUT.as_secs() + PRODUCTION_RETRY_DELAY.as_secs())
        * 1000
        * MAX_PERSIST_ATTEMPTS as u64
        + MIN_PERSIST_ATTEMPT_TIMEOUT_MS,
);

#[async_trait::async_trait]
pub(crate) trait NodeReadinessWriter: Send + Sync {
    async fn upsert(
        &self,
        node_did: &str,
        snapshot: &NodeReadinessSnapshot,
        updated_at: &str,
    ) -> Result<()>;
}

struct DefraNodeReadinessWriter {
    node: Arc<defra_node::Node>,
}

#[async_trait::async_trait]
impl NodeReadinessWriter for DefraNodeReadinessWriter {
    async fn upsert(
        &self,
        node_did: &str,
        snapshot: &NodeReadinessSnapshot,
        updated_at: &str,
    ) -> Result<()> {
        upsert_node_readiness(&self.node, node_did, snapshot, updated_at).await
    }
}

#[derive(Clone)]
struct ReadinessSource {
    active_generation: u64,
    default_agent_did: String,
    entries: BTreeMap<String, AgentReadinessSourceEntry>,
    slot_generations: BTreeMap<String, u64>,
}

#[derive(Clone)]
struct PublisherState {
    node_did: String,
    process_state: NodeReadinessProcessState,
    router_generation: u64,
    source: Option<ReadinessSource>,
    registered_slots: BTreeSet<(String, u64)>,
    demotions: BTreeMap<(String, u64), String>,
    persisted: Option<NodeReadinessSnapshot>,
    updated_at: String,
    persist_attempt_timeout: Option<Duration>,
    /// Latched by [`Command::MarkRouterFailed`] on the live state before its
    /// write, so a failed write does not lose it. No command clears it, so
    /// the published row stays not ready until a new process starts a new
    /// publisher.
    router_failed: bool,
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct FatalNodeReadinessWrite;

#[cfg(test)]
impl std::fmt::Display for FatalNodeReadinessWrite {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("injected fatal agent readiness write")
    }
}

#[cfg(test)]
impl std::error::Error for FatalNodeReadinessWrite {}

enum Command {
    Initialize {
        default_agent_did: String,
        ack: oneshot::Sender<Result<()>>,
    },
    PublishSource {
        source: ReadinessSource,
        ack: oneshot::Sender<Result<()>>,
    },
    ApplyProcess {
        action: ProcessAction,
        stuck_requests: bool,
        active_is_zero: bool,
        ack: oneshot::Sender<Result<Result<NodeReadinessProcessState, ProcessTransitionRefused>>>,
    },
    #[cfg(test)]
    SetProcess {
        state: NodeReadinessProcessState,
        ack: oneshot::Sender<Result<()>>,
    },
    SetRouterGeneration {
        generation: u64,
        ack: oneshot::Sender<Result<()>>,
    },
    MarkRouterFailed {
        ack: oneshot::Sender<Result<()>>,
    },
    RegisterSlot {
        agent_did: String,
        generation: u64,
        ack: oneshot::Sender<Result<()>>,
    },
    MarkSlotReady {
        agent_did: String,
        generation: u64,
        ack: oneshot::Sender<Result<bool>>,
    },
    DemoteSlot {
        agent_did: String,
        generation: u64,
        diagnostic: String,
        ack: oneshot::Sender<Result<bool>>,
    },
    RetireSlot {
        agent_did: String,
        generation: u64,
        ack: oneshot::Sender<Result<bool>>,
    },
    Close {
        ack: oneshot::Sender<Result<()>>,
    },
}

impl NodeReadinessPublisherHandle {
    pub(crate) fn start(
        node: Arc<defra_node::Node>,
        node_did: impl Into<String>,
    ) -> (NodeReadinessPublisherOwner, Self) {
        Self::start_with_writer_and_timeout(
            Arc::new(DefraNodeReadinessWriter { node }),
            node_did,
            PRODUCTION_RETRY_DELAY,
            Some(PRODUCTION_PERSIST_ATTEMPT_TIMEOUT),
        )
    }

    #[cfg(test)]
    pub(crate) fn start_with_writer(
        writer: Arc<dyn NodeReadinessWriter>,
        node_did: impl Into<String>,
        retry_delay: Duration,
    ) -> (NodeReadinessPublisherOwner, Self) {
        let persist_attempt_timeout = retry_delay
            .saturating_mul(MAX_PERSIST_ATTEMPTS as u32)
            .max(MIN_PERSIST_ATTEMPT_TIMEOUT);
        Self::start_with_writer_and_timeout(
            writer,
            node_did,
            retry_delay,
            Some(persist_attempt_timeout),
        )
    }

    #[cfg(test)]
    pub(crate) fn start_with_unbounded_test_clock(
        node: Arc<defra_node::Node>,
        node_did: impl Into<String>,
    ) -> (NodeReadinessPublisherOwner, Self) {
        Self::start_with_writer_and_timeout(
            Arc::new(DefraNodeReadinessWriter { node }),
            node_did,
            PRODUCTION_RETRY_DELAY,
            None,
        )
    }

    fn start_with_writer_and_timeout(
        writer: Arc<dyn NodeReadinessWriter>,
        node_did: impl Into<String>,
        retry_delay: Duration,
        persist_attempt_timeout: Option<Duration>,
    ) -> (NodeReadinessPublisherOwner, Self) {
        let (commands, receiver) = mpsc::channel(64);
        let (observation_tx, observation) = watch::channel(AgentAdmissionObservation::default());
        let cancel = CancellationToken::new();
        let command_timeout = persist_attempt_timeout.map(|attempt_timeout| {
            attempt_timeout
                .saturating_add(retry_delay)
                .saturating_mul(MAX_PERSIST_ATTEMPTS as u32)
                .saturating_add(MIN_PERSIST_ATTEMPT_TIMEOUT)
        });
        let task = nuclei::spawn(run_publisher(
            writer,
            PublisherState {
                node_did: node_did.into(),
                process_state: NodeReadinessProcessState::Uninitialized,
                router_generation: 0,
                source: None,
                registered_slots: BTreeSet::new(),
                demotions: BTreeMap::new(),
                persisted: None,
                updated_at: Utc::now().to_rfc3339(),
                persist_attempt_timeout,
                router_failed: false,
            },
            receiver,
            observation_tx,
            retry_delay,
            cancel.clone(),
        ));
        (
            NodeReadinessPublisherOwner {
                commands: commands.clone(),
                cancel: cancel.clone(),
                close_timeout: command_timeout,
                task,
            },
            Self {
                commands,
                observation,
                cancel,
                command_timeout,
            },
        )
    }

    pub(crate) fn observation(&self) -> AgentAdmissionObservation {
        self.observation.borrow().clone()
    }

    pub(crate) fn subscribe_observation(&self) -> watch::Receiver<AgentAdmissionObservation> {
        self.observation.clone()
    }

    pub(crate) async fn initialize(&self, default_agent_did: &str) -> Result<()> {
        self.send(|ack| Command::Initialize {
            default_agent_did: default_agent_did.to_string(),
            ack,
        })
        .await
    }

    pub(crate) async fn publish_snapshot(&self, snapshot: &ActiveRuntimeSnapshot) -> Result<()> {
        let agent_dids = snapshot
            .dispatchers
            .keys()
            .chain(snapshot.unavailable_agents.keys())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        let entries = agent_dids
            .into_iter()
            .map(|agent_did| {
                let entry = AgentReadinessSourceEntry {
                    agent_did: agent_did.clone(),
                    dispatcher_present: snapshot.dispatchers.contains_key(&agent_did),
                    unavailable_reason: snapshot
                        .unavailable_agents
                        .get(&agent_did)
                        .map(|unavailable| unavailable.public_reason),
                    startup_demoted: false,
                    effective_inference: snapshot
                        .agents
                        .get(&agent_did)
                        .map(|agent| agent.effective_inference()),
                };
                (agent_did, entry)
            })
            .collect();
        self.send(|ack| Command::PublishSource {
            source: ReadinessSource {
                active_generation: snapshot.generation,
                default_agent_did: snapshot.default_agent_did.clone(),
                entries,
                slot_generations: BTreeMap::new(),
            },
            ack,
        })
        .await
    }

    /// Writes the state Lean `ProcessState.next` allows from the state this
    /// publisher last persisted; a refused write leaves it unchanged.
    pub(crate) async fn apply_process_action(
        &self,
        action: ProcessAction,
        stuck_requests: bool,
        active_is_zero: bool,
    ) -> Result<Result<NodeReadinessProcessState, ProcessTransitionRefused>> {
        self.send(|ack| Command::ApplyProcess {
            action,
            stuck_requests,
            active_is_zero,
            ack,
        })
        .await
    }

    #[cfg(test)]
    pub(crate) async fn set_process_state(
        &self,
        state: impl Into<NodeReadinessProcessState>,
    ) -> Result<()> {
        self.send(|ack| Command::SetProcess {
            state: state.into(),
            ack,
        })
        .await
    }

    pub(crate) async fn set_router_generation(&self, generation: u64) -> Result<()> {
        self.send(|ack| Command::SetRouterGeneration { generation, ack })
            .await
    }

    /// Publishes that the request router terminally failed. The flag is
    /// latched for the life of this publisher (the process).
    pub(crate) async fn mark_router_failed(&self) -> Result<()> {
        self.send(|ack| Command::MarkRouterFailed { ack }).await
    }

    pub(crate) async fn register_slot(&self, agent_did: &str, generation: u64) -> Result<()> {
        self.send(|ack| Command::RegisterSlot {
            agent_did: agent_did.to_string(),
            generation,
            ack,
        })
        .await
    }

    pub(crate) async fn mark_slot_ready(&self, agent_did: &str, generation: u64) -> Result<bool> {
        self.send(|ack| Command::MarkSlotReady {
            agent_did: agent_did.to_string(),
            generation,
            ack,
        })
        .await
    }

    pub(crate) async fn demote_slot(
        &self,
        agent_did: &str,
        generation: u64,
        diagnostic: String,
    ) -> Result<bool> {
        self.send(|ack| Command::DemoteSlot {
            agent_did: agent_did.to_string(),
            generation,
            diagnostic,
            ack,
        })
        .await
    }

    pub(crate) async fn retire_slot(&self, agent_did: &str, generation: u64) -> Result<bool> {
        self.send(|ack| Command::RetireSlot {
            agent_did: agent_did.to_string(),
            generation,
            ack,
        })
        .await
    }

    async fn send<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
    ) -> Result<T> {
        let (ack, result) = oneshot::channel();
        if self.cancel.is_cancelled() {
            return Err(anyhow!("agent readiness publisher stopped"));
        }
        let enqueue = async { self.commands.send(command(ack)).await };
        let enqueue_result = match self.command_timeout {
            Some(timeout) => match nuclei::time::timeout(timeout, enqueue).await {
                Ok(result) => result,
                Err(_) => {
                    self.cancel.cancel();
                    return Err(anyhow!(
                        "agent readiness publisher command enqueue timed out"
                    ));
                }
            },
            None => enqueue.await,
        };
        match enqueue_result {
            Ok(()) => {}
            Err(_) => return Err(anyhow!("agent readiness publisher stopped")),
        }
        let acknowledgement = result;
        let acknowledgement_result = match self.command_timeout {
            Some(timeout) => match nuclei::time::timeout(timeout, acknowledgement).await {
                Ok(result) => result,
                Err(_) => {
                    self.cancel.cancel();
                    return Err(anyhow!(
                        "agent readiness publisher command acknowledgement timed out"
                    ));
                }
            },
            None => acknowledgement.await,
        };
        match acknowledgement_result {
            Ok(result) => result,
            Err(_) => Err(anyhow!("agent readiness publisher dropped acknowledgement")),
        }
    }
}

impl NodeReadinessPublisherOwner {
    pub(crate) async fn close(self) -> Result<()> {
        let (ack, result) = oneshot::channel();
        let close = async {
            self.commands
                .send(Command::Close { ack })
                .await
                .map_err(|_| anyhow!("agent readiness publisher stopped before close"))?;
            result
                .await
                .map_err(|_| anyhow!("agent readiness publisher dropped close acknowledgement"))?
        };
        let close_result = match self.close_timeout {
            Some(timeout) => match nuclei::time::timeout(timeout, close).await {
                Ok(result) => result,
                Err(_) => Err(anyhow!("agent readiness publisher close timed out")),
            },
            None => close.await,
        };
        if close_result.is_err() {
            self.cancel.cancel();
        }
        let mut task = self.task;
        let joined = match self.close_timeout {
            Some(timeout) => match nuclei::time::timeout(timeout, &mut task).await {
                Ok(joined) => joined,
                Err(_) => {
                    task.abort();
                    let _ = task.join().await;
                    return Err(close_result.err().unwrap_or_else(|| {
                        anyhow!("agent readiness publisher task shutdown timed out")
                    }));
                }
            },
            None => task
                .join()
                .await
                .map_err(|error| anyhow!("join agent readiness publisher: {error}"))?,
        };
        close_result?;
        joined
    }
}

async fn run_publisher(
    writer: Arc<dyn NodeReadinessWriter>,
    mut state: PublisherState,
    mut commands: mpsc::Receiver<Command>,
    observation: watch::Sender<AgentAdmissionObservation>,
    retry_delay: Duration,
    cancel: CancellationToken,
) -> Result<()> {
    // When, and after what wait, to write a latched router failure again whose
    // write failed. After a terminal router failure no other readiness write
    // may come, so the publisher retries it itself until it lands.
    let mut router_failed_retry: Option<(nuclei::time::Instant, Duration)> = None;
    loop {
        if router_failed_unpublished(&state) {
            router_failed_retry
                .get_or_insert_with(|| (nuclei::time::Instant::now() + retry_delay, retry_delay));
        } else {
            router_failed_retry = None;
        }
        let retry_at = router_failed_retry.map(|(at, _)| at);
        let command = nuclei::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            command = commands.recv() => match command {
                Some(command) => command,
                None => return Err(anyhow!(
                    "agent readiness publisher command channel closed"
                )),
            },
            _ = nuclei::time::sleep_until(retry_at.unwrap_or_else(nuclei::time::Instant::now)),
                if retry_at.is_some() =>
            {
                let candidate = state.clone();
                if let Err(error) = commit_candidate(
                    &writer,
                    &mut state,
                    candidate,
                    &observation,
                    retry_delay,
                    &cancel,
                )
                .await
                {
                    let waited = router_failed_retry.map_or(retry_delay, |(_, wait)| wait);
                    let wait = waited
                        .saturating_mul(2)
                        .min(ROUTER_FAILED_RETRY_MAX_DELAY.max(retry_delay));
                    // A stopping publisher returns on its next turn; don't claim a retry.
                    if !cancel.is_cancelled() {
                        tracing::warn!(
                            node_did = %state.node_did,
                            error = %error,
                            retry_in = ?wait,
                            "router failure is not yet in the agent readiness row; retrying"
                        );
                    }
                    router_failed_retry = Some((nuclei::time::Instant::now() + wait, wait));
                }
                continue;
            }
        };
        let close = matches!(&command, Command::Close { .. });
        match command {
            Command::Initialize {
                default_agent_did,
                ack,
            } => {
                let mut candidate = state.clone();
                candidate.process_state = NodeReadinessProcessState::Uninitialized;
                candidate.router_generation = 0;
                candidate.source = Some(ReadinessSource {
                    active_generation: 0,
                    default_agent_did: default_agent_did.clone(),
                    entries: BTreeMap::from([(
                        default_agent_did.clone(),
                        AgentReadinessSourceEntry {
                            agent_did: default_agent_did,
                            dispatcher_present: false,
                            unavailable_reason: Some(
                                AgentReadinessUnavailableReason::RuntimeConfigurationInvalid,
                            ),
                            startup_demoted: false,
                            effective_inference: None,
                        },
                    )]),
                    slot_generations: BTreeMap::new(),
                });
                let _ = ack.send(
                    commit_candidate(
                        &writer,
                        &mut state,
                        candidate,
                        &observation,
                        retry_delay,
                        &cancel,
                    )
                    .await,
                );
            }
            Command::PublishSource { mut source, ack } => {
                let mut candidate = state.clone();
                source.slot_generations = source
                    .entries
                    .iter()
                    .filter(|(_, entry)| entry.dispatcher_present)
                    .filter_map(|(agent_did, _)| {
                        candidate
                            .registered_slots
                            .iter()
                            .filter(|(registered_id, _)| registered_id == agent_did)
                            .map(|(_, generation)| *generation)
                            .max()
                            .map(|generation| (agent_did.clone(), generation))
                    })
                    .collect();
                candidate.source = Some(source);
                candidate.demotions.retain(|slot, _| {
                    candidate.registered_slots.contains(slot)
                        || candidate.source.as_ref().is_some_and(|source| {
                            source.slot_generations.get(&slot.0) == Some(&slot.1)
                        })
                });
                let _ = ack.send(
                    commit_candidate(
                        &writer,
                        &mut state,
                        candidate,
                        &observation,
                        retry_delay,
                        &cancel,
                    )
                    .await,
                );
            }
            Command::ApplyProcess {
                action,
                stuck_requests,
                active_is_zero,
                ack,
            } => {
                let result =
                    match state
                        .process_state
                        .transition(action, stuck_requests, active_is_zero)
                    {
                        Err(refused) => Ok(Err(refused)),
                        Ok(next) => {
                            let mut candidate = state.clone();
                            candidate.process_state = next;
                            commit_candidate(
                                &writer,
                                &mut state,
                                candidate,
                                &observation,
                                retry_delay,
                                &cancel,
                            )
                            .await
                            .map(|()| Ok(next))
                        }
                    };
                let _ = ack.send(result);
            }
            #[cfg(test)]
            Command::SetProcess {
                state: process,
                ack,
            } => {
                let mut candidate = state.clone();
                candidate.process_state = process;
                let _ = ack.send(
                    commit_candidate(
                        &writer,
                        &mut state,
                        candidate,
                        &observation,
                        retry_delay,
                        &cancel,
                    )
                    .await,
                );
            }
            Command::SetRouterGeneration { generation, ack } => {
                let mut candidate = state.clone();
                candidate.router_generation = generation;
                let _ = ack.send(
                    commit_candidate(
                        &writer,
                        &mut state,
                        candidate,
                        &observation,
                        retry_delay,
                        &cancel,
                    )
                    .await,
                );
            }
            Command::MarkRouterFailed { ack } => {
                // Latch on the live state before writing: if this write
                // fails, every later write still carries the flag, so no
                // later write can publish the node ready again.
                state.router_failed = true;
                let candidate = state.clone();
                let _ = ack.send(
                    commit_candidate(
                        &writer,
                        &mut state,
                        candidate,
                        &observation,
                        retry_delay,
                        &cancel,
                    )
                    .await,
                );
            }
            Command::RegisterSlot {
                agent_did,
                generation,
                ack,
            } => {
                let mut candidate = state.clone();
                candidate.registered_slots.insert((agent_did, generation));
                let _ = ack.send(
                    commit_candidate(
                        &writer,
                        &mut state,
                        candidate,
                        &observation,
                        retry_delay,
                        &cancel,
                    )
                    .await,
                );
            }
            Command::MarkSlotReady {
                agent_did,
                generation,
                ack,
            } => {
                let applied = state
                    .registered_slots
                    .contains(&(agent_did.clone(), generation));
                let mut candidate = state.clone();
                if applied {
                    candidate.demotions.remove(&(agent_did.clone(), generation));
                }
                let result = if applied {
                    commit_candidate(
                        &writer,
                        &mut state,
                        candidate,
                        &observation,
                        retry_delay,
                        &cancel,
                    )
                    .await
                    .map(|()| true)
                } else {
                    Ok(false)
                };
                let _ = ack.send(result);
            }
            Command::DemoteSlot {
                agent_did,
                generation,
                diagnostic,
                ack,
            } => {
                let applied = state
                    .registered_slots
                    .contains(&(agent_did.clone(), generation));
                let mut candidate = state.clone();
                if applied {
                    candidate
                        .demotions
                        .insert((agent_did, generation), diagnostic);
                }
                let result = if applied {
                    commit_candidate(
                        &writer,
                        &mut state,
                        candidate,
                        &observation,
                        retry_delay,
                        &cancel,
                    )
                    .await
                    .map(|()| true)
                } else {
                    Ok(false)
                };
                let _ = ack.send(result);
            }
            Command::RetireSlot {
                agent_did,
                generation,
                ack,
            } => {
                let applied = state
                    .registered_slots
                    .contains(&(agent_did.clone(), generation));
                let mut candidate = state.clone();
                if applied {
                    candidate
                        .registered_slots
                        .remove(&(agent_did.clone(), generation));
                    let source_uses_slot = candidate.source.as_ref().is_some_and(|source| {
                        source.slot_generations.get(&agent_did) == Some(&generation)
                    });
                    if source_uses_slot {
                        let source = candidate
                            .source
                            .as_mut()
                            .expect("source slot mapping implies initialized source");
                        source.slot_generations.remove(&agent_did);
                        if let Some(entry) = source.entries.get_mut(&agent_did) {
                            entry.dispatcher_present = false;
                            entry.unavailable_reason =
                                Some(AgentReadinessUnavailableReason::ExecutorStartFailed);
                        }
                    }
                    candidate.demotions.remove(&(agent_did, generation));
                }
                let result = if applied {
                    commit_candidate(
                        &writer,
                        &mut state,
                        candidate,
                        &observation,
                        retry_delay,
                        &cancel,
                    )
                    .await
                    .map(|()| true)
                } else {
                    Ok(false)
                };
                let _ = ack.send(result);
            }
            Command::Close { ack } => {
                let _ = ack.send(Ok(()));
            }
        }
        if close {
            return Ok(());
        }
    }
}

/// The router failure is latched but the last persisted row does not carry it:
/// its write failed and no later write has landed it yet.
fn router_failed_unpublished(state: &PublisherState) -> bool {
    state.router_failed
        && state.source.is_some()
        && !state
            .persisted
            .as_ref()
            .is_some_and(|persisted| persisted.router_failed)
}

async fn commit_candidate(
    writer: &Arc<dyn NodeReadinessWriter>,
    state: &mut PublisherState,
    mut candidate: PublisherState,
    observation: &watch::Sender<AgentAdmissionObservation>,
    retry_delay: Duration,
    cancel: &CancellationToken,
) -> Result<()> {
    let next_observation = persist_candidate(writer, &mut candidate, retry_delay, cancel).await?;
    *state = candidate;
    if *observation.borrow() != next_observation {
        observation.send_replace(next_observation);
    }
    Ok(())
}

async fn persist_candidate(
    writer: &Arc<dyn NodeReadinessWriter>,
    state: &mut PublisherState,
    retry_delay: Duration,
    cancel: &CancellationToken,
) -> Result<AgentAdmissionObservation> {
    let source = state
        .source
        .as_ref()
        .ok_or_else(|| anyhow!("agent readiness source is not initialized"))?;
    let sources = source.entries.values().cloned().map(|mut entry| {
        entry.startup_demoted =
            source
                .slot_generations
                .get(&entry.agent_did)
                .is_some_and(|slot_generation| {
                    state
                        .demotions
                        .contains_key(&(entry.agent_did.clone(), *slot_generation))
                });
        entry
    });
    let mut snapshot = project_node_readiness_source(
        state.process_state,
        source.active_generation,
        state.router_generation,
        source.default_agent_did.clone(),
        sources,
    )
    .map_err(anyhow::Error::msg)?;
    snapshot.router_failed = state.router_failed;
    if state.persisted.as_ref() != Some(&snapshot) {
        state.updated_at = Utc::now().to_rfc3339();
        for attempt in 1..=MAX_PERSIST_ATTEMPTS {
            let write = nuclei::select! {
                _ = cancel.cancelled() => {
                    return Err(anyhow!("agent readiness persistence cancelled"));
                }
                result = async {
                    match state.persist_attempt_timeout {
                        Some(timeout) => nuclei::time::timeout(
                            timeout,
                            writer.upsert(&state.node_did, &snapshot, &state.updated_at),
                        )
                        .await
                        .map_err(|_| anyhow!("agent readiness persistence attempt timed out"))?,
                        None => writer.upsert(&state.node_did, &snapshot, &state.updated_at).await,
                    }
                } => result,
            };
            match write {
                Ok(()) => break,
                Err(error) => {
                    if is_fatal_node_readiness_write(&error) || attempt == MAX_PERSIST_ATTEMPTS {
                        return Err(error);
                    }
                    tracing::warn!(
                        node_did = %state.node_did,
                        error = %error,
                        "agent readiness persistence failed; ordered owner will retry"
                    );
                    nuclei::select! {
                        _ = cancel.cancelled() => {
                            return Err(anyhow!("agent readiness persistence cancelled"));
                        }
                        _ = nuclei::time::sleep(retry_delay) => {}
                    }
                }
            }
        }
        state.persisted = Some(snapshot);
    }
    Ok(AgentAdmissionObservation {
        process_state: state.process_state,
        source_generation: source.active_generation,
        demotions: source
            .slot_generations
            .iter()
            .filter_map(|(agent_did, generation)| {
                state
                    .demotions
                    .get(&(agent_did.clone(), *generation))
                    .map(|diagnostic| (agent_did.clone(), diagnostic.clone()))
            })
            .collect(),
    })
}

fn is_fatal_node_readiness_write(error: &anyhow::Error) -> bool {
    gents_store::graphql::is_storage_full(error.as_ref()) || injected_fatal_write(error)
}

#[cfg(test)]
fn injected_fatal_write(error: &anyhow::Error) -> bool {
    error.downcast_ref::<FatalNodeReadinessWrite>().is_some()
}

#[cfg(not(test))]
fn injected_fatal_write(_error: &anyhow::Error) -> bool {
    false
}

pub(crate) async fn observe_prior_node_readiness(
    node: &std::sync::Arc<defra_node::Node>,
    node_did: &str,
) -> Result<gents_protocol::startup_recovery::PriorRunObservation> {
    use gents_protocol::startup_recovery::PriorRunObservation;

    anyhow::ensure!(
        node.node_identity_did() == Some(node_did),
        "readiness observation DID does not match the configured node identity"
    );
    let actor = identity::Did::new(node_did)?;
    gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        Some(actor.clone()),
        "readiness.observe_prior",
        |txn| {
            let actor = &actor;
            Box::pin(async move {
                let Some(row) =
                    gents_store::config_client::node_readiness::observe_published_readiness(
                        txn, actor,
                    )
                    .await?
                else {
                    return Ok::<_, anyhow::Error>(PriorRunObservation::first_start());
                };
                match gents_protocol::node_readiness::decode_node_readiness_snapshot(&row, node_did)
                {
                    Ok(snapshot) => Ok(PriorRunObservation::from_prior_process_state(Some(
                        snapshot.process_state,
                    ))),
                    Err(_) => Ok(PriorRunObservation::unknown()),
                }
            })
        },
    )
    .await
}

pub(crate) async fn claim_node_readiness_for_new_process(
    node: &std::sync::Arc<defra_node::Node>,
    node_did: &str,
) -> Result<gents_protocol::startup_recovery::PriorRunObservation> {
    use gents_protocol::document_query::{
        fields::node_readiness as readiness_fields, Filter, Input, Update,
    };
    use gents_protocol::startup_recovery::PriorRunObservation;
    anyhow::ensure!(
        node.node_identity_did() == Some(node_did),
        "readiness claim DID does not match the configured node identity"
    );
    let actor = identity::Did::new(node_did)?;
    let access = gents_store::config_client::ConfigAccess::local_as(node.clone(), actor.clone());
    let updated_at = Utc::now().to_rfc3339();
    access
        .transact_write("readiness.claim", |txn| {
            let actor = &actor;
            let updated_at = &updated_at;
            Box::pin(async move {
                let Some(row) =
                    gents_store::config_client::node_readiness::observe_published_readiness(
                        txn, actor,
                    )
                    .await?
                else {
                    return Ok::<_, anyhow::Error>(PriorRunObservation::first_start());
                };
                let Ok(mut snapshot) =
                    gents_protocol::node_readiness::decode_node_readiness_snapshot(&row, node_did)
                else {
                    return Ok(PriorRunObservation::unknown());
                };
                let observation =
                    PriorRunObservation::from_prior_process_state(Some(snapshot.process_state));
                // Lean `ProcessState.next` refuses to claim a clean Shutdown
                // row (nothing to recover), so its process state stays. A
                // router failure the stopped process left on it is still
                // cleared: the latch holds only until restart, and this is
                // the restart.
                let claimed = snapshot
                    .process_state
                    .next(ProcessAction::RestartClaim, false, false)
                    .unwrap_or(snapshot.process_state);
                if claimed == snapshot.process_state && !snapshot.router_failed {
                    return Ok(observation);
                }
                tracing::info!(
                    node_did,
                    claimed_process_state = snapshot.process_state.as_str(),
                    "claiming the readiness row a previous process left behind"
                );
                snapshot.process_state = claimed;
                // A new process owns this row now: rewrite it in the format
                // this build writes, and drop the predecessor's router failure
                // (latched only until restart).
                snapshot.format_version =
                    gents_protocol::node_readiness::NODE_READINESS_FORMAT_VERSION;
                snapshot.router_failed = false;
                let snapshot_json = serde_json::to_string(&snapshot)?;
                let update = Update::matching(
                    Filter::eq(readiness_fields::NODE_DID, node_did),
                    Input::new()
                        .set(readiness_fields::SNAPSHOT_JSON, snapshot_json.as_str())
                        .set(readiness_fields::UPDATED_AT, updated_at.as_str()),
                )
                .render();
                let response = txn.run(&update).await?;
                gents_protocol::graphql::extract_mutation_doc_id(&response, "NodeReadiness")
                    .context("readiness document disappeared while claiming")?;
                Ok(observation)
            })
        })
        .await
}

pub(crate) async fn upsert_node_readiness(
    node: &std::sync::Arc<defra_node::Node>,
    node_did: &str,
    snapshot: &NodeReadinessSnapshot,
    updated_at: &str,
) -> Result<()> {
    use gents_protocol::document_query::{
        fields::{node as node_fields, node_readiness as readiness_fields},
        Filter, Input, Query, QuerySet, Selection, Update,
    };
    anyhow::ensure!(
        node.node_identity_did() == Some(node_did),
        "readiness publisher DID does not match the configured node identity"
    );
    let actor = identity::Did::new(node_did)?;
    let access = gents_store::config_client::ConfigAccess::local_as(node.clone(), actor.clone());
    let snapshot_json = serde_json::to_string(snapshot)?;
    let escaped_did = escape_graphql_string(node_did);
    let escaped_snapshot = escape_graphql_string(&snapshot_json);
    let escaped_updated_at = escape_graphql_string(updated_at);
    let (doc_id, parent_id, pending) = access
        .transact_write("readiness.publish", |txn| {
            let actor = &actor;
            let escaped_did = &escaped_did;
            let escaped_snapshot = &escaped_snapshot;
            let escaped_updated_at = &escaped_updated_at;
            let snapshot_json = &snapshot_json;
            Box::pin(async move {
                let rendered = QuerySet::new()
                    .plain(
                        &Query::select(Selection::doc_id())
                            .filter(Filter::eq(node_fields::NODE_DID, node_did))
                            .limit(2),
                    )
                    .plain(
                        &Query::select(
                            Selection::doc_id()
                                .field(readiness_fields::NODE_DOC_ID)
                                .field(readiness_fields::PARENT_LINKED),
                        )
                        .filter(Filter::eq(readiness_fields::NODE_DID, node_did))
                        .limit(2),
                    )
                    .render();
                let response = txn.run(&rendered).await?;
                let parents = gents_protocol::graphql::graphql_rows_from_response(&response, "Node");
                let [parent] = parents.as_slice() else {
                    anyhow::bail!("readiness requires one visible Node parent");
                };
                let parent_id = parent["_docID"].as_str().filter(|id| !id.is_empty())
                    .context("readiness Node parent has no document ID")?.to_owned();
                let owners = txn.document_owners("Node", std::slice::from_ref(&parent_id)).await?;
                anyhow::ensure!(owners.len() == 1 && owners[0].visible && owners[0].owner.is_some(),
                    "readiness Node parent has no verified native owner");
                let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "NodeReadiness");
                anyhow::ensure!(rows.len() <= 1, "readiness document is ambiguous");
                if let Some(row) = rows.first() {
                    let doc_id = row["_docID"].as_str().filter(|id| !id.is_empty())
                        .context("readiness document has no ID")?.to_owned();
                    let owners = txn.document_owners("NodeReadiness", std::slice::from_ref(&doc_id)).await?;
                    anyhow::ensure!(owners.len() == 1 && owners[0].visible && owners[0].owner.as_ref() == Some(actor),
                        "readiness document has no matching native runtime owner");
                    anyhow::ensure!(row["node_doc_id"].as_str() == Some(parent_id.as_str()),
                        "readiness Node parent changed or is missing");
                    let linked = row["parent_linked"].as_bool()
                        .context("readiness parent publication marker is missing")?;
                    let update = Update::doc(
                        doc_id.as_str(),
                        Input::new()
                            .set(readiness_fields::SNAPSHOT_JSON, snapshot_json)
                            .set(readiness_fields::UPDATED_AT, updated_at),
                    )
                    .render();
                    let response = txn.run(&update).await?;
                    anyhow::ensure!(gents_protocol::graphql::extract_mutation_doc_id(&response, "NodeReadiness")? == doc_id,
                        "readiness document disappeared while publishing");
                    Ok::<_, anyhow::Error>((doc_id, parent_id, !linked))
                } else {
                    let response = txn.execute(&format!(
                        r#"mutation {{ create_NodeReadiness(input: {{node_did: "{escaped_did}", node_doc_id: "{}", parent_linked: false, snapshot_json: "{escaped_snapshot}", updated_at: "{escaped_updated_at}"}}) {{_docID}} }}"#,
                        escape_graphql_string(&parent_id)
                    )).await?;
                    let doc_id = gents_protocol::graphql::extract_mutation_doc_id(&response, "NodeReadiness")?;
                    Ok((doc_id, parent_id, true))
                }
            })
        })
        .await?;
    if pending {
        access
            .add_resource_relationship("NodeReadiness", &doc_id, "parent", "nodes", &parent_id)
            .await?;
        let marked = Update::doc(
            doc_id.as_str(),
            Input::new().set(readiness_fields::PARENT_LINKED, true),
        )
        .render();
        let response = access
            .write_rendered("readiness.mark_parent_linked", &marked)
            .await?;
        anyhow::ensure!(
            gents_protocol::graphql::extract_mutation_doc_id(&response, "NodeReadiness")? == doc_id,
            "readiness document disappeared before its parent link was recorded"
        );
    }
    if let Err(error) =
        gents_store::config_client::recover_deferred_node_operations(node, node_did).await
    {
        tracing::warn!(node_did, error = %error, "deferred node operation relationship recovery failed");
    }
    Ok(())
}

impl From<ProcessLifecycleState> for NodeReadinessProcessState {
    fn from(value: ProcessLifecycleState) -> Self {
        match value {
            ProcessLifecycleState::Uninitialized => Self::Uninitialized,
            ProcessLifecycleState::Recovering => Self::Recovering,
            ProcessLifecycleState::Ready => Self::Ready,
            ProcessLifecycleState::ShuttingDown => Self::ShuttingDown,
            ProcessLifecycleState::Shutdown => Self::Shutdown,
        }
    }
}

#[cfg(test)]
#[path = "node_readiness_publisher/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "node_readiness_publisher/deep_history_tests.rs"]
mod deep_history_tests;

#[cfg(test)]
mod candidate_conformance {
    use super::*;
    use crate::test_support::readiness::CandidateCommitWriter;
    use gents_lean_vocab::families::runtime_readiness_persistence_commit_candidates as family;

    #[nuclei::test(start_paused = true)]
    async fn generated_readiness_commits_keep_failed_candidates_unpublished() {
        for case in family::cases() {
            let writer = Arc::new(CandidateCommitWriter::default());
            let erased: Arc<dyn NodeReadinessWriter> = writer.clone();
            let mut state = PublisherState {
                node_did: "did:test:node".into(),
                process_state: NodeReadinessProcessState::Uninitialized,
                router_generation: 0,
                source: Some(ReadinessSource {
                    active_generation: 0,
                    default_agent_did: "agent".into(),
                    entries: BTreeMap::from([(
                        "agent".into(),
                        AgentReadinessSourceEntry {
                            effective_inference: None,

                            agent_did: "agent".into(),
                            dispatcher_present: false,
                            unavailable_reason: Some(
                                AgentReadinessUnavailableReason::RuntimeConfigurationInvalid,
                            ),
                            startup_demoted: false,
                        },
                    )]),
                    slot_generations: BTreeMap::new(),
                }),
                registered_slots: BTreeSet::new(),
                demotions: BTreeMap::new(),
                persisted: None,
                updated_at: String::new(),
                persist_attempt_timeout: Some(Duration::from_millis(1)),
                router_failed: false,
            };
            let (observation, observed) = watch::channel(AgentAdmissionObservation::default());
            let mut result = Vec::new();
            for update in &case.input.updates {
                *writer.results.lock().unwrap() = update.writes.iter().cloned().collect();
                let cancel = CancellationToken::new();
                if update.cancelled {
                    cancel.cancel();
                }
                let mut candidate = state.clone();
                candidate.process_state =
                    serde_json::from_value(serde_json::json!(update.process)).unwrap();
                let committed = commit_candidate(
                    &erased,
                    &mut state,
                    candidate,
                    &observation,
                    Duration::ZERO,
                    &cancel,
                )
                .await;
                let current = observed.borrow().clone();
                result.push(family::Observation {
                    accepted: committed.is_ok(),
                    storage_full: committed
                        .as_ref()
                        .err()
                        .is_some_and(|error| gents_store::graphql::is_storage_full(error.as_ref())),
                    process: serde_json::to_value(current.process_state)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .into(),
                    source_generation: current.source_generation,
                    demotions: current
                        .demotions
                        .into_iter()
                        .map(|(agent, reason)| format!("{agent}:{reason}"))
                        .collect(),
                    persisted: writer.persisted.lock().unwrap().clone(),
                });
            }
            case.check(result);
        }
    }
}
