import Proofs.Runtime.RouterRestart
import Proofs.Conformance.Family

namespace Conformance.RouterRestart

open Lean
open Proofs.Runtime.RouterRestart

structure LedgerInput where
  base : Nat
  cap : Nat
  stableMs : Nat
  maxFailedRestarts : Nat
  consecutive : Nat
  ranForMs : Nat
  jitterPermille : Nat
  deriving ToJson

/-- The delay after a failed run, or `none` once the router is Failed. -/
@[conformance_family]
def ledgerDecision : Family LedgerInput (Option Nat) where
  inputs :=
    [ ⟨1000, 60000, 300000, 5, 0, 0, 0⟩, ⟨1000, 60000, 300000, 5, 0, 0, 1000⟩,
      ⟨1000, 60000, 300000, 5, 0, 0, 500⟩, ⟨1000, 60000, 300000, 5, 4, 0, 1000⟩,
      ⟨1000, 60000, 300000, 5, 5, 0, 1000⟩, ⟨1000, 60000, 300000, 5, 2, 300000, 1000⟩,
      ⟨1000, 60000, 300000, 5, 2, 299999, 1000⟩, ⟨1000, 60000, 300000, 64, 19, 0, 1000⟩ ]
  model := fun i =>
    match afterFailure ⟨i.base, i.cap, i.stableMs, i.maxFailedRestarts⟩
        i.consecutive i.ranForMs i.jitterPermille with
    | (_, .after ms) => some ms
    | (_, .failed) => none

end Conformance.RouterRestart
