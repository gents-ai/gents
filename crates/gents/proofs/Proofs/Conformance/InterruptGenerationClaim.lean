import Proofs.Session.SessionQueue.InterruptGeneration
import Proofs.Conformance.Family

deriving instance Lean.ToJson for SessionQueue.InterruptGeneration.ObserverStep
deriving instance Lean.ToJson for SessionQueue.InterruptGeneration.DrainOutcome
attribute [conformance_function] SessionQueue.InterruptGeneration.observerStep
  SessionQueue.InterruptGeneration.drainOutcome

namespace Conformance.InterruptGenerationClaim

open Lean SessionQueue.InterruptGeneration

inductive Read where
  | found
  | noSession
  | unreadable
  deriving ToJson

structure Input where
  read : Read
  generation : Nat
  createsSession : Bool
  deriving ToJson

structure Output where
  recorded : Option Nat
  deriving ToJson

def markerRead (i : Input) : MarkerRead :=
  match i.read with
  | .found => .found i.generation
  | .noSession => .noSession
  | .unreadable => .unreadable

/-- The generation a claim records for each marker read. -/
@[conformance_family]
def claim : Family Input Output where
  inputs :=
    ([(Read.found, 0), (.found, 3), (.noSession, 0), (.unreadable, 0)] : List (Read × Nat)).flatMap
      fun (read, generation) => [false, true].map fun createsSession =>
        ({ read, generation, createsSession } : Input)
  model := fun i => { recorded := claimRecord (markerRead i) i.createsSession }

structure ClosedInput where
  generation : Nat
  /-- How often the marker was closed or reopened. -/
  toggles : Nat
  deriving ToJson

/-- What a claim records from a marker that was closed and reopened. -/
@[conformance_family]
def closedClaim : Family ClosedInput Output where
  inputs :=
    ([0, 1, 7] : List Nat).flatMap fun generation =>
      ([0, 1, 2, 3] : List Nat).map fun toggles => ({ generation, toggles } : ClosedInput)
  model := fun i =>
    { recorded := claimRecord (storedRead (Nat.repeat toggleClosed i.toggles (i.generation : Int))) false }

end Conformance.InterruptGenerationClaim
