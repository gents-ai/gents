/-!
# Managed scratch

One leased directory under `<home>/scratch/<class>/<key>` holds the working
state of the steps that run for one owner: a private directory per acquire
(its generation) and what those steps leave for later. The sweep decides, for
one leased directory, whether to keep it, clear the finished generations'
working state, or remove it.

A sweep pass is three steps. Under the registry lock it reads, in one read,
whether a lease is recorded for the key and the key's generation, and takes
the sweep request. Outside the lock it reads whether the owner is alive.
Under the lock again it compares the generation it read with the registry's
and applies `disposition`, clearing or removing before it lets the lock go.
`tla/ScratchLease.tla` checks the interleaving of concurrent passes with
acquire, release, the owner's deletion, its revival and a crash.

External premises, each of which a configuration of that spec removes:

- `acquire`, `release`, a pass's first step and the whole of its last step run
  under one host-wide registry lock. Only the liveness read is outside it. The
  lease records and the generation are read together: read apart, an acquire
  between the two reads is seen by neither.
- A generation is a persisted token never issued twice for a key: it outlives
  the directory's removal and the runtime's restart
  (`an_equal_generation_means_no_acquire`,
  `a_generation_reset_on_removal_is_issued_twice`).
- An acquire's registry update (generation, lease and attempt directory) is
  durable before the lease is used, and a lease record survives the runtime
  that wrote it. A crash therefore releases nothing: a lease stays held until
  its holder's process group is observed to have exited.
- `dead` is a positive observation that the owner's document is gone, and a
  gone owner comes back only by an acquire of its key.
- Only the runtime sweeps, so a crash ends every pass in flight. Other
  processes share the lock to acquire and release.

Decision: the sweep request is taken at the locked read and raised by a
release, the owner's deletion, a boot and a pass that could not decide
(`staysDue`). A request raised while a pass is in flight therefore survives
that pass.

Progress is conditional: a dead owner's directory is removed once acquires,
revivals and crashes stop, each running step ends, each orphaned holder exits
and a liveness read that decides arrives. The spec assumes that fairness; no
deadline is promised.

A sealed output is trusted by its digest, never by its presence, so a removal
interrupted part way is finished by the next pass and exposes nothing.
-/

namespace Scratch

/-- What the owner's liveness read answered. `unknown` is a read that could
not decide: the store was unavailable, or a process could not be observed. -/
inductive OwnerLiveness where
  | live
  | dead
  | unknown
  deriving DecidableEq, Repr

inductive Disposition where
  | keep
  | clearTmp
  | remove
  deriving DecidableEq, Repr

/-- What the sweep does with one leased directory. `held` and `liveness` are
what the sweep observed; `sameGeneration` is whether the registry's generation
of the key is still the one it observed.

Decision: an acquire since the observation voids it, whatever it saw, because
the new generation's step is running in the directory. A held directory is
never touched. Only an owner observed dead loses its directory; an owner whose
liveness is unknown keeps everything, its finished generations included, since
clearing them is the first half of a removal the sweep cannot yet justify. -/
def disposition (liveness : OwnerLiveness) (held sameGeneration : Bool) : Disposition :=
  if !sameGeneration || held then .keep
  else match liveness with
    | .live => .clearTmp
    | .dead => .remove
    | .unknown => .keep

/-- Whether this pass raises the sweep request again. A pass that could not
decide (the generation moved, or the owner's liveness was unknown while
nothing held the directory) raises it, so the next pass needs no later
release, deletion or boot. A pass that saw the directory held raises
nothing: the release of that lease requests the sweep. -/
def staysDue (liveness : OwnerLiveness) (held sameGeneration : Bool) : Bool :=
  !sameGeneration || (!held && decide (liveness = .unknown))

theorem held_is_never_touched (liveness : OwnerLiveness) (sameGeneration : Bool) :
    disposition liveness true sameGeneration = .keep := by
  cases liveness <;> cases sameGeneration <;> rfl

theorem a_stale_observation_touches_nothing (liveness : OwnerLiveness) (held : Bool) :
    disposition liveness held false = .keep := by
  cases liveness <;> cases held <;> rfl

theorem an_unknown_owner_keeps_everything (held sameGeneration : Bool) :
    disposition .unknown held sameGeneration = .keep := by
  cases held <;> cases sameGeneration <;> rfl

theorem a_live_owner_is_never_removed (held sameGeneration : Bool) :
    disposition .live held sameGeneration ≠ .remove := by
  cases held <;> cases sameGeneration <;> decide

theorem remove_iff (liveness : OwnerLiveness) (held sameGeneration : Bool) :
    disposition liveness held sameGeneration = .remove ↔
      liveness = .dead ∧ held = false ∧ sameGeneration = true := by
  cases liveness <;> cases held <;> cases sameGeneration <;> decide

theorem clear_tmp_iff (liveness : OwnerLiveness) (held sameGeneration : Bool) :
    disposition liveness held sameGeneration = .clearTmp ↔
      liveness = .live ∧ held = false ∧ sameGeneration = true := by
  cases liveness <;> cases held <;> cases sameGeneration <;> decide

/-- Nothing is forgotten: a pass that keeps the directory and does not raise
the request again saw it held, and the release of that lease raises it. -/
theorem a_kept_pass_that_is_not_due_was_held (liveness : OwnerLiveness)
    (held sameGeneration : Bool)
    (kept : disposition liveness held sameGeneration = .keep)
    (settled : staysDue liveness held sameGeneration = false) : held = true := by
  cases liveness <;> cases held <;> cases sameGeneration <;> simp_all [disposition, staysDue]

/-- Every pass acts, waits on a lease whose release requests the sweep, or
requests the sweep itself. -/
theorem every_pass_acts_waits_on_a_lease_or_stays_due (liveness : OwnerLiveness)
    (held sameGeneration : Bool) :
    disposition liveness held sameGeneration ≠ .keep ∨ held = true ∨
      staysDue liveness held sameGeneration = true := by
  cases liveness <;> cases held <;> cases sameGeneration <;> decide

/-- A pass that acts is finished: the sweep is requested again only by a
later release, deletion or boot. -/
theorem a_pass_that_acts_is_not_due (liveness : OwnerLiveness) (held sameGeneration : Bool)
    (acts : disposition liveness held sameGeneration ≠ .keep) :
    staysDue liveness held sameGeneration = false := by
  cases liveness <;> cases held <;> cases sameGeneration <;> simp_all [disposition, staysDue]

/-- What changes a key's generation: an acquire issues the next one, and the
sweep removes the directory. -/
inductive RegistryEvent where
  | acquire
  | remove
  deriving DecidableEq, Repr

/-- The generation after one registry update. `persists` is whether the
generation outlives the directory's removal. -/
def nextGeneration (persists : Bool) (generation : Nat) : RegistryEvent → Nat
  | .acquire => generation + 1
  | .remove => if persists then generation else 0

def generationAfter (persists : Bool) (generation : Nat) (events : List RegistryEvent) : Nat :=
  events.foldl (nextGeneration persists) generation

theorem a_persisted_generation_never_decreases (generation : Nat) (events : List RegistryEvent) :
    generation ≤ generationAfter true generation events := by
  induction events generalizing generation with
  | nil => exact Nat.le_refl generation
  | cons event rest step =>
    have first : generation ≤ nextGeneration true generation event := by
      cases event <;> simp [nextGeneration]
    exact Nat.le_trans first (step (nextGeneration true generation event))

/-- What `sameGeneration` establishes. With a persisted generation, a pass
whose last step reads the generation its first step read knows that no
acquire happened in between, whatever else did: the lease it read absent is
still absent of any newer step, and the directory holds no step it did not
see. -/
theorem an_equal_generation_means_no_acquire (generation : Nat) (events : List RegistryEvent)
    (same : generationAfter true generation events = generation) :
    RegistryEvent.acquire ∉ events := by
  induction events generalizing generation with
  | nil => simp
  | cons event rest step =>
    cases event with
    | acquire =>
      have grew := a_persisted_generation_never_decreases (generation + 1) rest
      simp only [generationAfter, List.foldl_cons, nextGeneration] at same grew
      omega
    | remove =>
      have rest_same : generationAfter true generation rest = generation := by
        simpa [generationAfter, nextGeneration] using same
      simpa using step generation rest_same

/-- Why the generation must outlive the directory. Reset on removal, the
generation a pass read is issued again by the first acquire after another
pass removed the directory, so the comparison passes over a running step. -/
theorem a_generation_reset_on_removal_is_issued_twice :
    generationAfter false 1 [.remove, .acquire] = 1 ∧
    RegistryEvent.acquire ∈ [RegistryEvent.remove, RegistryEvent.acquire] := by
  decide

end Scratch
