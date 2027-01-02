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

structure ClosingInput where
  stored : Int
  /-- The closing a run asks to open again. -/
  closing : Int
  deriving ToJson

structure ClosingOutput where
  closed : Int
  reopened : Option Int
  recorded : Option Nat
  deriving ToJson

/-- What closing and opening write, and what a claim records from the marker. -/
@[conformance_family]
def closing : Family ClosingInput ClosingOutput where
  inputs :=
    ([-8, -2, -1, 0, 1, 7] : List Int).flatMap fun stored =>
      ([-8, -2, -1, 0, 7] : List Int).map fun closing => ({ stored, closing } : ClosingInput)
  model := fun i =>
    { closed := close i.stored
      reopened := reopen i.stored i.closing
      recorded := claimRecord (storedRead i.stored) false }
end Conformance.InterruptGenerationClaim
