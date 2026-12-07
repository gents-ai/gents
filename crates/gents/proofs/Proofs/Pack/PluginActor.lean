/-! # Background WASM pack actor admission and P2P stream routing

A pack plugin may declare `actor` to run as a node-supervised persistent WASM
actor over `gents::host_call`, with optional pack-scoped local durable KV
(`x/pack/<ns>/<pack>/`), multiplexed `defra-pinc` stream protocols, watched
DefraDB collections, and periodic timer ticks.

- Declaration admission (`admitDeclaration`): an actor must import only
  `host_call`, cannot coexist with a native `service`, `job`, or `model_slot`,
  must declare at least one actor capability, and must have valid protocol
  names and a non-spinning tick interval (`>= 10ms` when set).
- Inbound stream routing (`routeInboundStream`): the host verifies the remote
  peer's `PeerId <-> DID` identity via `defra-pinc` before delivering any
  frame to a WASM guest; unregistered actors, undeclared protocols, unverified
  peers, and full inboxes are dropped fail-closed. -/

namespace Pack.PluginActor

inductive StreamRouteAction
  | deliver
  | dropUnregistered
  | dropUndeclaredProtocol
  | dropUnverifiedPeer
  | dropBackpressure
  deriving DecidableEq, Repr

/-- Whether a plugin's `actor` declaration is admissible. -/
def admitDeclaration
    (importsHostCall : Bool)
    (otherHostImports : Bool)
    (isJob : Bool)
    (hasService : Bool)
    (hasModelSlot : Bool)
    (protocolsValid : Bool)
    (tickIntervalValid : Bool)
    (hasAnyCapability : Bool) : Bool :=
  importsHostCall
    && !otherHostImports
    && !isJob
    && !hasService
    && !hasModelSlot
    && protocolsValid
    && tickIntervalValid
    && hasAnyCapability

/-- Host decision for an inbound frame on `/gents/pack-stream/1` (or bulk). -/
def routeInboundStream
    (actorRegistered : Bool)
    (protocolDeclared : Bool)
    (peerDidVerified : Bool)
    (inboxHasCapacity : Bool) : StreamRouteAction :=
  if !actorRegistered then .dropUnregistered
  else if !protocolDeclared then .dropUndeclaredProtocol
  else if !peerDidVerified then .dropUnverifiedPeer
  else if !inboxHasCapacity then .dropBackpressure
  else .deliver

theorem actor_requires_host_call
    (other isJob hasService hasModel protos tick cap : Bool) :
    admitDeclaration false other isJob hasService hasModel protos tick cap = false := by
  simp [admitDeclaration]

theorem actor_never_coexists_with_service_or_job
    (hc other hasModel protos tick cap : Bool) :
    admitDeclaration hc other true false hasModel protos tick cap = false ∧
    admitDeclaration hc other false true hasModel protos tick cap = false := by
  simp [admitDeclaration]

theorem unverified_peer_never_delivered (reg proto cap : Bool) :
    routeInboundStream reg proto false cap ≠ .deliver := by
  cases reg <;> cases proto <;> cases cap <;> decide

theorem undeclared_protocol_never_delivered (reg ver cap : Bool) :
    routeInboundStream reg false ver cap ≠ .deliver := by
  cases reg <;> cases ver <;> cases cap <;> decide

theorem unregistered_actor_never_delivered (proto ver cap : Bool) :
    routeInboundStream false proto ver cap ≠ .deliver := by
  cases proto <;> cases ver <;> cases cap <;> decide

theorem delivered_iff_all_checks_hold (reg proto ver cap : Bool) :
    routeInboundStream reg proto ver cap = .deliver ↔
      (reg = true ∧ proto = true ∧ ver = true ∧ cap = true) := by
  cases reg <;> cases proto <;> cases ver <;> cases cap <;> decide

end Pack.PluginActor
