import Proofs.Store.Identity.NodePublication

/-! Pure periodic peer-publication gating decision for a P2P-capable node.

Composes store-provider eligibility (`Identity.NodePublication.Loop`) with
P2P transport state and observed peer audience. A node whose transport is
enabled (`pinc`) and whose provider permits publication keeps its endpoint
ready to accept inbound peers, enrollment, and pairing while idling periodic
peer heartbeats whenever it has confirmed that no connected peer, active
enrolled peer, replicator, or hub exists. If an audience observation fails
without any positive audience signal, the node fails open rather than entering
peerless idle. -/

namespace P2pBroadcastGating

open Identity.NodePublication (Loop)

inductive TransportMode where
  /-- P2P transport is disabled (`--p2p-transport none`). -/
  | disabled
  /-- P2P transport is enabled (`pinc`). -/
  | enabled
  deriving DecidableEq, Repr

inductive BroadcastActivity where
  /-- Transport is off; no P2P endpoint or periodic publication runs. -/
  | disabled
  /-- Transport is enabled, but the store provider waits for transport grants
  (`Identity.NodePublication.Loop.idle`). -/
  | awaitsTransportGrants
  /-- Transport is ready to accept peers and the provider permits publication,
  but confirmed audience is empty so periodic peer heartbeats stay idle. -/
  | idleNoPeers
  /-- No positive audience signal was seen and at least one audience observation
  failed; periodic publication does not suppress into peerless idle. -/
  | observationUnavailable
  /-- At least one connected peer, active enrolled peer, replicator, or hub
  exists; periodic peer publication is active. -/
  | active
  deriving DecidableEq, Repr

/-- Composed periodic peer-publication activity decision. -/
def activity
    (transport : TransportMode)
    (provider : Loop)
    (audienceKnown : Bool)
    (hasConnectedPeers : Bool)
    (hasEnrolledPeers : Bool)
    (hasReplicators : Bool)
    (hasHub : Bool) : BroadcastActivity :=
  match transport, provider with
  | .disabled, _ => .disabled
  | .enabled, .idle => .awaitsTransportGrants
  | .enabled, .beats =>
    if hasConnectedPeers || hasEnrolledPeers || hasReplicators || hasHub then
      .active
    else if audienceKnown then
      .idleNoPeers
    else
      .observationUnavailable

/-- Whether a heartbeat tick may write a peer record under this decision. -/
def writesPeerRecord (state : BroadcastActivity) : Bool :=
  match state with
  | .active | .observationUnavailable => true
  | .disabled | .awaitsTransportGrants | .idleNoPeers => false

theorem disabled_transport_is_always_disabled
    (provider : Loop) (known connected enrolled replicators hub : Bool) :
    activity .disabled provider known connected enrolled replicators hub = .disabled := rfl

theorem provider_idle_awaits_transport_grants
    (known connected enrolled replicators hub : Bool) :
    activity .enabled .idle known connected enrolled replicators hub = .awaitsTransportGrants := rfl

theorem confirmed_peerless_enabled_node_is_idle :
    activity .enabled .beats true false false false false = .idleNoPeers := rfl

theorem unknown_audience_never_enters_peerless_idle
    (connected enrolled replicators hub : Bool) :
    activity .enabled .beats false connected enrolled replicators hub ≠ .idleNoPeers := by
  cases connected <;> cases enrolled <;> cases replicators <;> cases hub <;> decide

theorem any_audience_activates_enabled_node
    (known connected enrolled replicators hub : Bool)
    (h : connected = true ∨ enrolled = true ∨ replicators = true ∨ hub = true) :
    activity .enabled .beats known connected enrolled replicators hub = .active := by
  cases known <;> cases connected <;> cases enrolled <;> cases replicators <;> cases hub <;>
    simp_all [activity]

theorem active_iff_enabled_provider_beats_and_has_audience
    (transport : TransportMode)
    (provider : Loop)
    (known connected enrolled replicators hub : Bool) :
    activity transport provider known connected enrolled replicators hub = .active ↔
      transport = .enabled ∧ provider = .beats ∧
        (connected = true ∨ enrolled = true ∨ replicators = true ∨ hub = true) := by
  cases transport <;> cases provider <;> cases known <;>
    cases connected <;> cases enrolled <;> cases replicators <;> cases hub <;> decide

theorem idle_iff_enabled_provider_beats_and_confirmed_peerless
    (transport : TransportMode)
    (provider : Loop)
    (known connected enrolled replicators hub : Bool) :
    activity transport provider known connected enrolled replicators hub = .idleNoPeers ↔
      transport = .enabled ∧ provider = .beats ∧ known = true ∧
        connected = false ∧ enrolled = false ∧ replicators = false ∧ hub = false := by
  cases transport <;> cases provider <;> cases known <;>
    cases connected <;> cases enrolled <;> cases replicators <;> cases hub <;> decide

theorem no_write_when_disabled_awaiting_grants_or_peerless
    (transport : TransportMode)
    (provider : Loop)
    (known connected enrolled replicators hub : Bool) :
    writesPeerRecord (activity transport provider known connected enrolled replicators hub) = false ↔
      transport = .disabled ∨ provider = .idle ∨
        (known = true ∧ connected = false ∧ enrolled = false ∧ replicators = false ∧ hub = false) := by
  cases transport <;> cases provider <;> cases known <;>
    cases connected <;> cases enrolled <;> cases replicators <;> cases hub <;> decide

end P2pBroadcastGating
