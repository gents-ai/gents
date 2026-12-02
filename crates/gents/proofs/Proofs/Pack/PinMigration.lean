import Proofs.Shared.Basic

namespace PackPinMigration

/-- A pack update sees an existing Tools reference with no digest, the exact
installed digest this update replaces, or some other digest. The update
derives the old digest from its previous installation receipt and the next
digest from the reviewed replacement artifact. -/
inductive Pin where
  | unpinned | previous | different
  deriving DecidableEq, Repr

/-- A named Tools document can move its exact previous pin only for a plugin
the current pack update replaces. An ordinary update names no Tools. -/
def stage (named replacing : Bool) (pin : Pin) : Bool :=
  named && replacing && decide (pin = .previous)

theorem stage_exact (named replacing : Bool) (pin : Pin) :
    stage named replacing pin = true ↔ named = true ∧ replacing = true ∧ pin = .previous := by
  simp [stage, and_assoc]

/-- The signed install transaction compares the prepared physical Tools
document, its before value and the previous installation receipt. Native ACP decides whether its signer can
write that document; the installer uses the same actor for the pin and the
pack publication. It compares before any pack document changes. A reviewed
pack document that already writes those exact revised pins satisfies the
staged moves in the same transaction. A failed comparison or denied write
aborts the update. -/
def publish (staged beforeMatches acpPermits : Bool) : Bool :=
  staged && beforeMatches && acpPermits

theorem publish_exact (staged beforeMatches acpPermits : Bool) :
    publish staged beforeMatches acpPermits = true ↔
      staged = true ∧ beforeMatches = true ∧ acpPermits = true := by
  simp [publish, and_assoc]

end PackPinMigration
