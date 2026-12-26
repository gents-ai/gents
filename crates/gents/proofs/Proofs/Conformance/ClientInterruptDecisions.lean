import Proofs.Clients.ClientShell.InterruptControl
import Proofs.Conformance.Functions.Session

namespace ClientShell.InterruptControl

deriving instance Lean.ToJson for Phase, Control, Identity, Route, Placement, LocalInput, SteerAction, ComposerAction
attribute [conformance_function] control composerAction acceptsPress acceptsEscape placement preserveFeedback steerAction staleTip refreshSoon

structure RoutingInput where
  phase : Phase
  latest : Option RequestId
  turn : Option ClientTurnState
  requested : List Identity
  observed : Bool
  deriving Lean.ToJson

@[conformance_family]
def routing : Conformance.Family RoutingInput Route where
  inputs := [Phase.active, .submitting, .awaiting, .idle, .blocked].flatMap fun phase =>
    [none, some 3].flatMap fun latest =>
    [none, some ClientTurnState.waitingForClaim, some .running, some .interrupted,
      some .completed, some .failed, some .superseded].flatMap fun turn =>
    [[], [⟨1, 2, 3⟩], [⟨4, 2, 3⟩, ⟨1, 5, 3⟩, ⟨1, 2, 6⟩]].flatMap fun requested =>
    [false, true].map fun observed => { phase, latest, turn, requested, observed }
  model := fun i => route i.phase 1 2 i.latest i.turn i.requested i.observed

end ClientShell.InterruptControl
