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

/-- On a first install of a pack (no prior `PackInstallation` record, e.g. a
home created via `gents config apply`), a pin on a named Tools document whose
digest is not installed in the local plugin home (`pinInstalled = false`) and
differs from the published digest (`differs = true`) is a dangling prior-home
pin and may be staged for atomic migration inside the publishing transaction.
A pin whose digest is installed locally, or a pack that already has a prior
installation record, is never treated as dangling. -/
def stageDangling (named hasPriorInstallation pinInstalled differs : Bool) : Bool :=
  named && !hasPriorInstallation && !pinInstalled && differs

theorem stageDangling_exact (named hasPriorInstallation pinInstalled differs : Bool) :
    stageDangling named hasPriorInstallation pinInstalled differs = true ↔
      named = true ∧ hasPriorInstallation = false ∧ pinInstalled = false ∧ differs = true := by
  simp [stageDangling, and_assoc]

theorem stageDangling_never_moves_installed_pin (named hasPriorInstallation differs : Bool) :
    stageDangling named hasPriorInstallation true differs = false := by
  simp [stageDangling]

theorem stageDangling_requires_no_prior_installation (named pinInstalled differs : Bool) :
    stageDangling named true pinInstalled differs = false := by
  simp [stageDangling]

theorem stageDangling_requires_named (hasPriorInstallation pinInstalled differs : Bool) :
    stageDangling false hasPriorInstallation pinInstalled differs = false := by
  simp [stageDangling]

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

/-- What a publication does with one Tools document that pins the plugin to a
digest other than the one it publishes. -/
inductive PinOutcome where
  | untouched
  | moved
  | abort
  | conflict
  deriving DecidableEq, Repr

/-- The pin handoff of one Tools document. `staged` is `stage` of what the
install prepared, `pinned` whether the document pins a digest at all,
`beforeMatches` whether the document and the previous installation are, in the
publishing transaction, what was prepared, and `acpPermits` whether the signer
may write the document.

Decision: a staged pin moves with the publication or the publication aborts.
A pin that is not staged and names a digest is left as its owner set it, and
it refuses the publication: published beside it, the plugin it selects would
no longer be the digest it names (`Configuration.pluginReplacementSafe`). An
unpinned selection follows whatever is installed. -/
def pinHandoff (staged pinned beforeMatches acpPermits : Bool) : PinOutcome :=
  if staged then
    if publish staged beforeMatches acpPermits then .moved else .abort
  else if pinned then .conflict
  else .untouched

/-- What the publishing transaction observed of one Tools document that pins
the plugin to a digest other than the one it publishes. `pin` is its pin as the
install prepared it. -/
structure PinObservation where
  named : Bool
  replacing : Bool
  pin : Pin
  beforeMatches : Bool
  acpPermits : Bool
  deriving DecidableEq, Repr

def PinObservation.outcome (observation : PinObservation) : PinOutcome :=
  pinHandoff (stage observation.named observation.replacing observation.pin)
    (observation.pin != .unpinned) observation.beforeMatches observation.acpPermits

inductive Publication where
  | refused
  | conflicted
  | aborted
  | published
  deriving DecidableEq, Repr

/-- The one publishing transaction of a plugin install: the artifact and
every staged pin, or nothing.

Decision: an install the transaction does not admit publishes nothing. A pin
that would survive the publication naming another digest refuses it before
any staged pin is weighed, because only its owner can repair it and previewing
again cannot. A staged pin that cannot move aborts the whole publication. -/
def publication (admitted : Bool) (pins : List PinObservation) : Publication :=
  if !admitted then .refused
  else if pins.any (·.outcome == .conflict) then .conflicted
  else if pins.any (·.outcome == .abort) then .aborted
  else .published

/-- What a preview reports as ready: the publication it shows publishes when
every pin stands as the preview read it. A preview cannot test the signer's
write, so it reads every pin as permitted. -/
def ready (pins : List PinObservation) : Bool :=
  publication true pins == .published

theorem nothing_is_published_without_admission (admitted : Bool) (pins : List PinObservation)
    (published : publication admitted pins = .published) : admitted = true := by
  cases admitted <;> simp_all [publication]

/-- A pin moves only inside a publication, and only when it is the exact
digest being replaced, its Tools document is named and unchanged since it was
prepared, and the signer may write it. -/
theorem a_pin_moves_only_when_staged_unchanged_and_permitted (pin : PinObservation)
    (moved : pin.outcome = .moved) :
    pin.named = true ∧ pin.replacing = true ∧ pin.pin = .previous ∧
      pin.beforeMatches = true ∧ pin.acpPermits = true := by
  obtain ⟨named, replacing, kind, beforeMatches, acpPermits⟩ := pin
  cases named <;> cases replacing <;> cases kind <;> cases beforeMatches <;> cases acpPermits <;>
    simp_all [PinObservation.outcome, pinHandoff, stage, publish]

/-- A pin its owner set to another digest is never moved, by any install: it
refuses the publication instead. -/
theorem a_custom_pin_is_never_moved (named replacing beforeMatches acpPermits : Bool) :
    (PinObservation.mk named replacing .different beforeMatches acpPermits).outcome =
      .conflict := by
  cases named <;> cases replacing <;> rfl

/-- A pin that names a digest and is not staged refuses the publication,
whatever else the transaction observed. -/
theorem a_surviving_pin_refuses_the_publication (pins : List PinObservation)
    (pin : PinObservation) (member : pin ∈ pins)
    (unstaged : stage pin.named pin.replacing pin.pin = false)
    (pinned : pin.pin ≠ .unpinned) :
    publication true pins = .conflicted := by
  have conflicts : pin.outcome = .conflict := by
    simp [PinObservation.outcome, pinHandoff, unstaged, pinned]
  have found : pins.any (·.outcome == .conflict) = true :=
    List.any_eq_true.mpr ⟨pin, member, by simp [conflicts]⟩
  simp [publication, found]

/-- A Tools document edited between prepare and publication, or one the
signer may no longer write, aborts the whole publication when no surviving
pin refused it first. -/
theorem a_staged_pin_that_cannot_move_aborts_the_publication (pins : List PinObservation)
    (pin : PinObservation) (member : pin ∈ pins)
    (staged : stage pin.named pin.replacing pin.pin = true)
    (blocked : pin.beforeMatches = false ∨ pin.acpPermits = false)
    (noConflict : pins.any (·.outcome == .conflict) = false) :
    publication true pins = .aborted := by
  have aborts : pin.outcome = .abort := by
    rcases blocked with blocked | blocked <;>
      simp [PinObservation.outcome, pinHandoff, staged, blocked, publish]
  have found : pins.any (·.outcome == .abort) = true :=
    List.any_eq_true.mpr ⟨pin, member, by simp [aborts]⟩
  simp [publication, found, noConflict]

/-- A published install moved every pin it staged and left no other pin
naming a digest. -/
theorem a_published_install_leaves_only_moved_or_unpinned (pins : List PinObservation)
    (pin : PinObservation) (member : pin ∈ pins)
    (published : publication true pins = .published) :
    pin.outcome = .moved ∨ pin.outcome = .untouched := by
  have noConflicts : pins.any (·.outcome == .conflict) = false := by
    cases found : pins.any (·.outcome == .conflict)
    · rfl
    · simp [publication, found] at published
  have noAborts : pins.any (·.outcome == .abort) = false := by
    cases found : pins.any (·.outcome == .abort)
    · rfl
    · simp [publication, noConflicts, found] at published
  have noConflict : pin.outcome ≠ .conflict := fun conflicts => by
    have found : pins.any (·.outcome == .conflict) = true :=
      List.any_eq_true.mpr ⟨pin, member, by simp [conflicts]⟩
    simp [found] at noConflicts
  have noAbort : pin.outcome ≠ .abort := fun aborts => by
    have found : pins.any (·.outcome == .abort) = true :=
      List.any_eq_true.mpr ⟨pin, member, by simp [aborts]⟩
    simp [found] at noAborts
  cases outcome : pin.outcome with
  | moved => exact Or.inl rfl
  | untouched => exact Or.inr rfl
  | abort => exact absurd outcome noAbort
  | conflict => exact absurd outcome noConflict

/-- A preview is ready exactly when no pin it read would survive naming
another digest: the pins it reads are as prepared and permitted, so none
aborts. -/
theorem ready_iff_no_surviving_pin (pins : List PinObservation)
    (asRead : ∀ pin ∈ pins, pin.beforeMatches = true ∧ pin.acpPermits = true) :
    ready pins = true ↔ ∀ pin ∈ pins, pin.outcome ≠ .conflict := by
  have noAbort : pins.any (·.outcome == .abort) = false := by
    rw [List.any_eq_false]
    intro pin member
    obtain ⟨before, acp⟩ := asRead pin member
    obtain ⟨named, replacing, kind, beforeMatches, acpPermits⟩ := pin
    simp only at before acp
    subst before acp
    cases named <;> cases replacing <;> cases kind <;>
      simp [PinObservation.outcome, pinHandoff, stage, publish]
  constructor
  · intro isReady pin member conflicts
    have found : pins.any (·.outcome == .conflict) = true :=
      List.any_eq_true.mpr ⟨pin, member, by simp [conflicts]⟩
    simp [ready, publication, found] at isReady
  · intro none
    have noConflict : pins.any (·.outcome == .conflict) = false := by
      rw [List.any_eq_false]
      intro pin member
      simpa using none pin member
    simp [ready, publication, noConflict, noAbort]

end PackPinMigration
