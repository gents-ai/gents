/-! Pure broadcast-gating decision for a P2P-capable node.

A node whose transport is enabled (`pinc`) keeps its endpoint ready to accept
inbound peers, enrollment, and pairing, while idling peer publishing whenever
no connected peer, active enrolled peer, replicator, or hub exists. As soon as
any of those audience members exists, publishing becomes active again. -/

namespace P2pBroadcastGating

inductive TransportMode where
  /-- P2P transport is disabled (`--p2p-transport none`). -/
  | disabled
  /-- P2P transport is enabled (`pinc`). -/
  | enabled
  deriving DecidableEq, Repr

inductive BroadcastActivity where
  /-- Transport is off; no P2P endpoint or publishing runs. -/
  | disabled
  /-- Transport is ready to accept peers, but no peer, replicator, or hub
  exists so periodic peer publishing stays idle. -/
  | idleNoPeers
  /-- At least one peer, replicator, or hub exists; publishing is active. -/
  | active
  deriving DecidableEq, Repr

/-- Pure broadcast-gating owner: decides whether P2P publishing is disabled,
idle because no peer/replicator/hub exists, or active. -/
def decide
    (transport : TransportMode)
    (hasConnectedPeers : Bool)
    (hasEnrolledPeers : Bool)
    (hasReplicators : Bool)
    (hasHub : Bool) : BroadcastActivity :=
  match transport with
  | .disabled => .disabled
  | .enabled =>
    if hasConnectedPeers || hasEnrolledPeers || hasReplicators || hasHub then
      .active
    else
      .idleNoPeers

theorem disabled_transport_is_always_disabled
    (connected enrolled replicators hub : Bool) :
    decide .disabled connected enrolled replicators hub = .disabled := rfl

theorem peerless_enabled_transport_is_idle :
    decide .enabled false false false false = .idleNoPeers := rfl

theorem any_audience_activates_enabled_transport
    (connected enrolled replicators hub : Bool)
    (h : connected = true ∨ enrolled = true ∨ replicators = true ∨ hub = true) :
    decide .enabled connected enrolled replicators hub = .active := by
  cases connected <;> cases enrolled <;> cases replicators <;> cases hub <;> simp_all [decide]

theorem active_iff_enabled_and_has_audience
    (transport : TransportMode)
    (connected enrolled replicators hub : Bool) :
    decide transport connected enrolled replicators hub = .active ↔
      transport = .enabled ∧
        (connected = true ∨ enrolled = true ∨ replicators = true ∨ hub = true) := by
  cases transport <;> cases connected <;> cases enrolled <;> cases replicators <;> cases hub <;>
    decide

theorem idle_iff_enabled_and_peerless
    (transport : TransportMode)
    (connected enrolled replicators hub : Bool) :
    decide transport connected enrolled replicators hub = .idleNoPeers ↔
      transport = .enabled ∧
        connected = false ∧ enrolled = false ∧ replicators = false ∧ hub = false := by
  cases transport <;> cases connected <;> cases enrolled <;> cases replicators <;> cases hub <;>
    decide

end P2pBroadcastGating
