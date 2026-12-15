/-!
# Managed scratch

One leased directory under `<home>/scratch/<class>/<key>` holds the working
state of the steps that run for one owner: a private directory per acquire
(its generation) and what those steps leave for later. The sweep decides, for
one leased directory, whether to keep it, clear the finished generations'
working state, or remove it.

A sweep pass is three steps. Under the registry lock it reads, in one read,
whether a lease is recorded for the key, the key's generation and how many
sweep requests were raised for it. Outside the lock it reads whether the owner
is alive. Under the lock again it compares the generation it read with the
registry's, applies `disposition`, clearing or removing before it lets the
lock go, and settles the requests it read (`Request.settle`).
`tla/ScratchLease.tla` checks the interleaving of concurrent passes with
acquire, release, the owner's deletion, its revival, a pass that is cancelled
and a crash.

External premises, each of which a configuration of that spec removes:

- `acquire`, `release`, a pass's first step and the whole of its last step run
  under one host-wide registry lock. Only the liveness read is outside it. The
  lease records and the generation are read together: read apart, an acquire
  between the two reads is seen by neither.
- A generation is a persisted token never issued twice for a key: it outlives
  the directory's removal and the runtime's restart
  (`an_equal_generation_means_no_acquire`,
  `a_generation_reset_on_removal_is_issued_twice`).
- An acquire's registry update (generation and lease) is durable before the
  lease is used, and a lease record survives the runtime that wrote it. A
  crash therefore releases nothing: a lease stays held until its holder's
  process group is observed to have exited.
- `dead` is a positive observation that the owner's document is gone, and a
  gone owner comes back only by an acquire of its key.
- Only the runtime sweeps, so a crash ends every pass in flight. Other
  processes share the lock to acquire and release.

Decision: a key's directory exists only while its record does. An acquire
makes its record durable before it creates a directory, so an acquire that
ends part way leaves a lease whose holder is later observed gone, never a
directory nothing records. An acquire that cannot create its directory
withdraws its lease and requests the sweep of what it left; when it left no
directory and no other lease is recorded it drew a generation and nothing
else (`KeyRegistry.step` on `otherAcquire`), and no record is kept. A removal
makes the directory's unlinking durable before it forgets the record, so a
removal that ends part way leaves a record the next pass finishes.

Decision: whether a lease's holder has exited is asked outside the lock, of
the generation and holder read under it, and applied under the lock to the
lease of that generation if it is still recorded. A generation is issued
once, so the lease the answer is applied to is the lease it was asked about.

Decision: the sweep request is raised by a release, the owner's deletion and
a boot, and settled by a pass's last step up to what its first step read
(`Request`). A pass that could not decide settles nothing (`staysDue`), and
neither does one that never reaches its last step.

Progress is conditional: a dead owner's directory is removed once acquires,
revivals, cancellations and crashes stop, each running step ends, each
orphaned holder exits and a liveness read that decides arrives. The spec
assumes that fairness; no deadline is promised.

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

/-- Whether this pass leaves the sweep request it read unsettled. A pass that
could not decide (the generation moved, or the owner's liveness was unknown
while nothing held the directory) settles nothing, so the next pass needs no
later release, deletion or boot. A pass that saw the directory held settles
what it read: the release of that lease requests the sweep. -/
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

/-- Nothing is forgotten: a pass that keeps the directory and settles the
request it read saw it held, and the release of that lease raises a new one. -/
theorem a_kept_pass_that_is_not_due_was_held (liveness : OwnerLiveness)
    (held sameGeneration : Bool)
    (kept : disposition liveness held sameGeneration = .keep)
    (settled : staysDue liveness held sameGeneration = false) : held = true := by
  cases liveness <;> cases held <;> cases sameGeneration <;> simp_all [disposition, staysDue]

/-- Every pass acts, waits on a lease whose release requests the sweep, or
leaves the request it read unsettled. -/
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

/-- The sweep request of one key, as its record holds it: how many requests
were raised and how many of them a pass has settled. The key is due while one
is unsettled.

Decision: a pass's locked read takes nothing. Its last step settles the
requests that read saw, unless the pass stays due. A request raised while a
pass is in flight is later than what the pass settles and survives it
(`a_request_raised_during_a_pass_survives_it`); a pass that ends before its
last step, because its caller stopped waiting at the liveness read or the
runtime is gone, settled nothing, so the key is due to the next pass with no
release, deletion or boot in between. -/
structure Request where
  raised : Nat
  settled : Nat
  deriving DecidableEq, Repr

def Request.due (request : Request) : Bool := decide (request.settled < request.raised)

def Request.raise (request : Request) : Request := { request with raised := request.raised + 1 }

/-- A pass's last step on the request: `seen` is the `raised` its first step
read. -/
def Request.settle (request : Request) (seen : Nat) (staysDue : Bool) : Request :=
  if staysDue then request else { request with settled := max request.settled seen }

theorem a_raised_request_is_due (request : Request) (ordered : request.settled ≤ request.raised) :
    request.raise.due = true := by
  simp only [Request.due, Request.raise, decide_eq_true_eq]
  omega

theorem a_pass_that_stays_due_settles_nothing (request : Request) (seen : Nat) :
    request.settle seen true = request := by
  simp [Request.settle]

theorem a_request_raised_during_a_pass_survives_it (request : Request) (seen : Nat)
    (staysDue : Bool) (ordered : request.settled ≤ request.raised) (read : seen ≤ request.raised) :
    (request.raise.settle seen staysDue).due = true := by
  cases staysDue <;>
    simp only [Request.due, Request.raise, Request.settle, Bool.false_eq_true, if_false, if_true,
      decide_eq_true_eq] <;> omega

/-- A pass that decided leaves nothing due of what it read: with no request
raised since its first step, the key is due again only by a later release,
deletion or boot. -/
theorem a_pass_settles_what_it_read (request : Request) :
    (request.settle request.raised false).due = false := by
  simp only [Request.due, Request.settle, Bool.false_eq_true, if_false, decide_eq_false_iff_not]
  omega

theorem settling_keeps_the_request_ordered (request : Request) (seen : Nat) (staysDue : Bool)
    (ordered : request.settled ≤ request.raised) (read : seen ≤ request.raised) :
    (request.settle seen staysDue).settled ≤ (request.settle seen staysDue).raised := by
  cases staysDue <;> simp only [Request.settle, Bool.false_eq_true, if_false, if_true] <;> omega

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

/-- The registry's realization of a persisted generation: one host-wide
counter that every acquire of any key advances and nothing resets, and a
key's record that holds the generation its last acquire drew.

Decision: a key's record is removed with its directory. A pass reads the
generation only from a record, so it never observes an absent one; when the
record is gone by its last step the generations differ and the pass keeps
(`a_stale_observation_touches_nothing`), and there is nothing left of the key
to request a sweep for. A later acquire of the key draws from the counter, so
it never issues a generation a pass has read
(`an_equal_recorded_generation_means_no_acquire`).

External premise: the counter is a 64-bit unsigned integer. An acquire at its
last value is refused, never wrapped, so the counter stays the unbounded one
modelled here for as long as it issues anything. -/
structure KeyRegistry where
  next : Nat
  record : Option Nat
  deriving DecidableEq, Repr

/-- What changes a host's registry as one key sees it: its own acquire, its
directory's removal, and an acquire of another key. -/
inductive HostEvent where
  | acquire
  | remove
  | otherAcquire
  deriving DecidableEq, Repr

def KeyRegistry.step (registry : KeyRegistry) : HostEvent → KeyRegistry
  | .acquire => { next := registry.next + 1, record := some registry.next }
  | .remove => { registry with record := none }
  | .otherAcquire => { registry with next := registry.next + 1 }

def KeyRegistry.after (registry : KeyRegistry) (events : List HostEvent) : KeyRegistry :=
  events.foldl KeyRegistry.step registry

private theorem a_record_stays_at_or_above (bound : Nat) (events : List HostEvent) :
    ∀ registry : KeyRegistry, bound ≤ registry.next →
      (∀ generation, registry.record = some generation → bound ≤ generation) →
      ∀ generation, (registry.after events).record = some generation → bound ≤ generation := by
  induction events with
  | nil => intro registry _ recorded generation found; exact recorded generation found
  | cons event rest step =>
    intro registry below recorded
    refine step (registry.step event) ?_ ?_
    · cases event <;> simp only [KeyRegistry.step] <;> omega
    · cases event with
      | acquire =>
        intro generation found
        simp only [KeyRegistry.step, Option.some.injEq] at found
        omega
      | remove => intro generation found; simp [KeyRegistry.step] at found
      | otherAcquire => exact recorded

private theorem an_acquire_records_a_fresh_generation (events : List HostEvent) :
    ∀ registry : KeyRegistry, HostEvent.acquire ∈ events →
      ∀ generation, (registry.after events).record = some generation →
        registry.next ≤ generation := by
  induction events with
  | nil => intro _ member; simp at member
  | cons event rest step =>
    intro registry member generation found
    cases event with
    | acquire =>
      exact a_record_stays_at_or_above registry.next rest (registry.step .acquire)
        (by simp only [KeyRegistry.step]; omega)
        (by
          intro recorded held
          simp only [KeyRegistry.step, Option.some.injEq] at held
          omega)
        generation found
    | remove =>
      have later : HostEvent.acquire ∈ rest := by simpa using member
      exact step (registry.step .remove) later generation found
    | otherAcquire =>
      have later : HostEvent.acquire ∈ rest := by simpa using member
      have grown := step (registry.step .otherAcquire) later generation found
      simp only [KeyRegistry.step] at grown
      omega

/-- With the host-wide counter, a pass whose last step reads the recorded
generation its first step read knows the key was not acquired in between,
though the record may have been removed and other keys acquired. -/
theorem an_equal_recorded_generation_means_no_acquire (registry : KeyRegistry)
    (generation : Nat) (events : List HostEvent) (recorded : registry.record = some generation)
    (issued : generation < registry.next)
    (same : (registry.after events).record = some generation) :
    HostEvent.acquire ∉ events := by
  intro member
  have fresh := an_acquire_records_a_fresh_generation events registry member generation same
  have _ := recorded
  omega

end Scratch
