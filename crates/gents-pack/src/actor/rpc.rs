//! In-process sibling RPC router from foreground pack plugins to background WASM actors.
//!
//! A foreground plugin declaring `actor_calls: ["<actor_name>"]` can send bounded
//! request/response calls to a sibling background actor in the same owning pack
//! whose declaration enables `actor.accept_calls: true`. Routing and fail-closed
//! admission follow Lean `Pack.PluginActor.routeSiblingActorCall`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use nuclei::sync::{mpsc, oneshot, Notify};
use rapidhash::{HashMapExt, RapidHashMap};
use serde::{Deserialize, Serialize};

pub const ACTOR_CALL_INBOX_CAPACITY: usize = 64;
pub const MAX_ACTOR_CALL_PAYLOAD_BYTES: usize = 1024 * 1024;
pub const DEFAULT_ACTOR_CALL_TIMEOUT: Duration = Duration::from_secs(30);

pub fn encode_actor_payload_b64(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

pub fn decode_actor_payload_b64(encoded: &str) -> std::result::Result<Vec<u8>, String> {
    B64.decode(encoded)
        .map_err(|err| format!("invalid base64 payload: {err}"))
}

#[derive(Debug, thiserror::Error)]
pub enum ActorCallError {
    #[error("actor call target `{target}` is not declared in this plugin's `actor_calls`")]
    UndeclaredTarget { target: String },
    #[error("actor call target `{target}` does not belong to the caller's owning pack")]
    DifferentOwnerPack { target: String },
    #[error("sibling actor `{target}` is not running or does not accept calls")]
    ActorNotRunning { target: String },
    #[error("sibling actor `{target}` call inbox is full")]
    Backpressure { target: String },
    #[error("actor call payload exceeds max size ({bytes} bytes > {max} bytes)")]
    PayloadTooLarge { bytes: usize, max: usize },
    #[error("sibling actor `{target}` call timed out after {timeout_ms}ms")]
    Timeout { target: String, timeout_ms: u64 },
    #[error("sibling actor `{target}` exited before replying")]
    ActorExited { target: String },
    #[error("sibling actor `{target}` returned an error: {message}")]
    ActorRejected { target: String, message: String },
}

/// Lean owner: `Pack.PluginActor.ActorCallRouteAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorCallRouteAction {
    Deliver,
    DropUndeclaredTarget,
    DropDifferentOwnerPack,
    DropActorNotRunning,
    DropBackpressure,
}

/// Lean owner: `Pack.PluginActor.routeSiblingActorCall`.
pub fn route_sibling_actor_call(
    target_declared: bool,
    same_owner_pack: bool,
    actor_running: bool,
    inbox_has_capacity: bool,
) -> ActorCallRouteAction {
    if !target_declared {
        ActorCallRouteAction::DropUndeclaredTarget
    } else if !same_owner_pack {
        ActorCallRouteAction::DropDifferentOwnerPack
    } else if !actor_running {
        ActorCallRouteAction::DropActorNotRunning
    } else if !inbox_has_capacity {
        ActorCallRouteAction::DropBackpressure
    } else {
        ActorCallRouteAction::Deliver
    }
}

pub struct InboundActorCall {
    pub call_id: String,
    pub caller_did: String,
    pub payload: Vec<u8>,
    pub reply: oneshot::Sender<std::result::Result<Vec<u8>, String>>,
}

pub struct SiblingActorCall<'a> {
    pub target_name: &'a str,
    pub target_coordinate: &'a str,
    pub caller_allowed_targets: &'a [String],
    pub caller_owner_pack: Option<&'a str>,
    pub caller_did: &'a str,
    pub payload: Vec<u8>,
    pub timeout: Duration,
}

struct RegisteredActorTarget {
    generation: u64,
    owner_pack: Option<String>,
    tx: mpsc::Sender<InboundActorCall>,
}

pub struct ActorCallRegistrationGuard {
    router: Arc<PackActorCallRouter>,
    actor_coordinate: String,
    generation: u64,
}

impl Drop for ActorCallRegistrationGuard {
    fn drop(&mut self) {
        if let Ok(mut actors) = self.router.actors.write() {
            if actors
                .get(&self.actor_coordinate)
                .is_some_and(|entry| entry.generation == self.generation)
            {
                actors.remove(&self.actor_coordinate);
            }
        }
    }
}

pub struct PackActorCallRouter {
    actors: RwLock<RapidHashMap<String, RegisteredActorTarget>>,
    registered: Notify,
    next_call_id: AtomicU64,
    next_generation: AtomicU64,
}

impl PackActorCallRouter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            actors: RwLock::new(RapidHashMap::new()),
            registered: Notify::new(),
            next_call_id: AtomicU64::new(1),
            next_generation: AtomicU64::new(1),
        })
    }

    pub fn register(
        self: &Arc<Self>,
        actor_coordinate: String,
        owner_pack: Option<String>,
    ) -> (mpsc::Receiver<InboundActorCall>, ActorCallRegistrationGuard) {
        let (tx, rx) = mpsc::channel(ACTOR_CALL_INBOX_CAPACITY);
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut actors) = self.actors.write() {
            actors.insert(
                actor_coordinate.clone(),
                RegisteredActorTarget {
                    generation,
                    owner_pack,
                    tx,
                },
            );
        }
        self.registered.notify_waiters();
        (
            rx,
            ActorCallRegistrationGuard {
                router: Arc::clone(self),
                actor_coordinate,
                generation,
            },
        )
    }

    pub fn has_actor(&self, actor_coordinate: &str) -> bool {
        self.actors.read().ok().is_some_and(|actors| {
            actors
                .get(actor_coordinate)
                .is_some_and(|e| !e.tx.is_closed())
        })
    }

    pub async fn wait_for_actor(&self, actor_coordinate: &str) {
        loop {
            let notified = self.registered.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            if self.has_actor(actor_coordinate) {
                return;
            }
            notified.await;
        }
    }

    pub async fn call(
        &self,
        request: SiblingActorCall<'_>,
    ) -> std::result::Result<Vec<u8>, ActorCallError> {
        if request.payload.len() > MAX_ACTOR_CALL_PAYLOAD_BYTES {
            return Err(ActorCallError::PayloadTooLarge {
                bytes: request.payload.len(),
                max: MAX_ACTOR_CALL_PAYLOAD_BYTES,
            });
        }
        let target_declared = request
            .caller_allowed_targets
            .iter()
            .any(|allowed| allowed == request.target_name);
        let target = self.actors.read().ok().and_then(|actors| {
            actors
                .get(request.target_coordinate)
                .map(|entry| (entry.owner_pack.clone(), entry.tx.clone()))
        });
        let actor_running = target.as_ref().is_some_and(|(_, tx)| !tx.is_closed());
        let same_owner_pack = match (request.caller_owner_pack, target.as_ref()) {
            (Some(caller_pack), Some((Some(target_pack), _))) => caller_pack == target_pack,
            // When the target is not registered yet, preserve the Lean decision order
            // so callers with a valid owning pack get ActorNotRunning rather than
            // DifferentOwnerPack.
            (Some(_), None) => true,
            _ => false,
        };
        let pre_route =
            route_sibling_actor_call(target_declared, same_owner_pack, actor_running, true);
        match pre_route {
            ActorCallRouteAction::DropUndeclaredTarget => {
                return Err(ActorCallError::UndeclaredTarget {
                    target: request.target_name.to_owned(),
                });
            }
            ActorCallRouteAction::DropDifferentOwnerPack => {
                return Err(ActorCallError::DifferentOwnerPack {
                    target: request.target_name.to_owned(),
                });
            }
            ActorCallRouteAction::DropActorNotRunning => {
                return Err(ActorCallError::ActorNotRunning {
                    target: request.target_name.to_owned(),
                });
            }
            ActorCallRouteAction::DropBackpressure => {
                return Err(ActorCallError::Backpressure {
                    target: request.target_name.to_owned(),
                });
            }
            ActorCallRouteAction::Deliver => {}
        }

        let Some((_, tx)) = target else {
            return Err(ActorCallError::ActorNotRunning {
                target: request.target_name.to_owned(),
            });
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        let call_id = format!("call-{}", self.next_call_id.fetch_add(1, Ordering::Relaxed));
        let inbound = InboundActorCall {
            call_id,
            caller_did: request.caller_did.to_owned(),
            payload: request.payload,
            reply: reply_tx,
        };
        if let Err(err) = tx.try_send(inbound) {
            let (running_now, has_cap) = match err {
                mpsc::error::TrySendError::Full(_) => (true, false),
                mpsc::error::TrySendError::Closed(_) => (false, false),
            };
            return match route_sibling_actor_call(true, true, running_now, has_cap) {
                ActorCallRouteAction::DropActorNotRunning => Err(ActorCallError::ActorNotRunning {
                    target: request.target_name.to_owned(),
                }),
                _ => Err(ActorCallError::Backpressure {
                    target: request.target_name.to_owned(),
                }),
            };
        }

        match nuclei::time::timeout(request.timeout, reply_rx).await {
            Ok(Ok(Ok(bytes))) => Ok(bytes),
            Ok(Ok(Err(message))) => Err(ActorCallError::ActorRejected {
                target: request.target_name.to_owned(),
                message,
            }),
            Ok(Err(_)) => Err(ActorCallError::ActorExited {
                target: request.target_name.to_owned(),
            }),
            Err(_) => Err(ActorCallError::Timeout {
                target: request.target_name.to_owned(),
                timeout_ms: u64::try_from(request.timeout.as_millis()).unwrap_or(u64::MAX),
            }),
        }
    }
}
