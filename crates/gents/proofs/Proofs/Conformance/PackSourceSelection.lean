import Proofs.Conformance.Family

namespace Conformance.PackSourceSelection

open Lean

def select (sameDigest : Bool) (prior proposed : Option String) : Option String :=
  if sameDigest && (proposed.isNone || proposed == some "installed") then prior else proposed

theorem installed_keeps_prior (prior : Option String) :
    select true prior (some "installed") = prior := by simp [select]

structure SelectionInput where
  sameDigest : Bool
  prior : Option String
  proposed : Option String
  deriving ToJson

@[conformance_family]
def selection : Conformance.Family SelectionInput (Option String) where
  inputs :=
    [false, true].flatMap fun sameDigest =>
      ([none, some "registry"] : List (Option String)).flatMap fun prior =>
        ([none, some "installed", some "store"] : List (Option String)).map fun proposed =>
          { sameDigest, prior, proposed }
  model := fun i => select i.sameDigest i.prior i.proposed

end Conformance.PackSourceSelection
