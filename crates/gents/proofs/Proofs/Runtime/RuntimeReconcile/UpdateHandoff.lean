namespace RuntimeReconcile.UpdateHandoff
inductive Phase where
  | staged | registered | accepted | retired | released | backedUp | installed | healthy | failed
  deriving DecidableEq, Repr
inductive Action where
  | register (verified : Bool)
  | acknowledge
  | retire (authenticatedIdle : Bool)
  | release (storeExclusive : Bool)
  | backup (complete : Bool)
  | install (unchanged : Bool)
  | installSameBuild (unchanged : Bool)
  | verify (buildReady : Bool)
  | fail
  deriving DecidableEq, Repr
/-- Native-service handoff, not an agent job lifecycle. Inputs come from the
existing authenticated retirement, store lock, and native service owners.
Registration verification includes a readiness acknowledgement from the independently
supervised helper, before the initiating tool acknowledges acceptance.
Idle is never inferred from durable request rows. The adapter keeps persisted
drain/health deadlines; one persisted post-resume health grace permits forward
startup after offline intervals, without unbounded crash-driven extension.
Binary replacement (`install`) requires a cold backup because a different build
may migrate the store on startup; reconfiguring the identical build
(`installSameBuild`) writes only service/network settings and may proceed once
the store is exclusively released. -/
def step (phase : Phase) : Action → Option Phase
  | .register verified => if phase = .staged ∧ verified then some .registered else none
  | .acknowledge => if phase = .registered then some .accepted else none
  | .retire idle => if phase = .accepted ∧ idle then some .retired else none
  | .release exclusive => if phase = .retired ∧ exclusive then some .released else none
  | .backup complete => if phase = .released ∧ complete then some .backedUp else none
  | .install unchanged => if phase = .backedUp ∧ unchanged then some .installed else none
  | .installSameBuild unchanged =>
      if (phase = .released ∨ phase = .backedUp) ∧ unchanged then some .installed else none
  | .verify ready => if phase = .installed ∧ ready then some .healthy else none
  | .fail => if phase ≠ .healthy ∧ phase ≠ .failed then some .failed else none

inductive Registrant where
  | submitter | status
  deriving DecidableEq, Repr

inductive HelperRegistration where
  | register | helperOwns | finished | submitterOwns
  deriving DecidableEq, Repr

/-- Whether a caller registers an operation's update helper job, decided under
the operation's `helper.lock` on the receipt read under it. The lock's holder is
either the helper, from its start through the terminal cleanup that removes its
job definition, or a registrant deciding this same question; before
acknowledgement that registrant can only be the submitter (`statusTakesLock`).
So a caller that cannot take the lock leaves registration to its holder.
External premise: the lock is an OS advisory lock, which the kernel drops when
its holder exits. A finished operation's helper only retires again. Before
acknowledgement the submitter owns registration and waits for the helper
itself. -/
def helperRegistration (caller : Registrant) (lockTaken : Bool) (phase : Phase) :
    HelperRegistration :=
  if !lockTaken then .helperOwns
  else match phase, caller with
    | .healthy, _ | .failed, _ => .finished
    | .staged, .status | .registered, .status => .submitterOwns
    | _, _ => .register

/-- Whether a status reader takes the operation's `helper.lock` for the phase it
read before locking. Before acknowledgement only the submitter and the helper
may contend for the lock, so a submitter that cannot take it knows the helper
holds it; submitters of one home are serialized by their submission lock. A
stale pre-lock read there can only skip a registration that a later status read
or the submitter performs. -/
def statusTakesLock (phase : Phase) : Bool :=
  match phase with
  | .accepted | .retired | .released | .backedUp | .installed => true
  | _ => false

/-- Whether a candidate's preflight may create a staged operation. `verified`
is the digest, platform, handoff and schema checks the candidate reports.
Keychain custody additionally needs the candidate to have read this home's
store key with Keychain interaction disabled: a build the Keychain item does
not trust would otherwise block on an approval dialog after the old runtime
retired. Other custody keeps its existing preflight.
External premise: the Keychain item's access list matches the candidate's code
requirement, not its path, so the private staged copy decides as the file the
service will run. -/
def preflight (verified keychainCustody keyReadableWithoutInteraction : Bool) :
    Option Phase :=
  if verified && (!keychainCustody || keyReadableWithoutInteraction) then some .staged
  else none

theorem unreadable_keychain_never_staged (verified : Bool) :
    preflight verified true false = none := by
  simp [preflight]

theorem other_custody_unchanged (verified readable : Bool) :
    preflight verified false readable = (if verified then some .staged else none) := by
  cases verified <;> simp [preflight]

/-- Registration starts only from the phase preflight admitted: a refused
candidate has no receipt and so no registration. -/
def registerAfterPreflight (verified keychainCustody keyReadable : Bool) : Option Phase :=
  (preflight verified keychainCustody keyReadable).bind fun phase => step phase (.register true)

theorem rejected_preflight_cannot_register (verified keychain readable : Bool)
    (h : preflight verified keychain readable = none) :
    registerAfterPreflight verified keychain readable = none := by
  simp [registerAfterPreflight, h]

theorem unreadable_keychain_cannot_register (verified : Bool) :
    registerAfterPreflight verified true false = none := by
  simp [registerAfterPreflight, preflight]

/-- A different executable may migrate before readiness; it is never rolled
back after a startup attempt or publication of its service definition: a
reboot/external start can open that definition after helper death. Reconfiguration of the identical digest may be
restored after idle retirement/store exclusion. The adapter validates identity,
definitions and network and never force-stops active work. -/
def canRestore (phase : Phase) (candidateMayHaveOpened sameBuild : Bool) : Bool :=
  (!candidateMayHaveOpened || sameBuild) && (phase == .retired || phase == .released ||
    phase == .backedUp || phase == .installed)

theorem changed_build_restore_requires_unopened_candidate (phase : Phase) (opened : Bool)
    (h : canRestore phase opened false = true) : opened = false := by
  cases opened <;> simp_all [canRestore]

theorem retirement_requires_acknowledgement (phase : Phase) (idle : Bool) (next : Phase)
    (h : step phase (.retire idle) = some next) : phase = .accepted ∧ idle = true := by
  simp only [step] at h
  split at h <;> simp_all

theorem installation_requires_cold_backup (phase : Phase) (unchanged : Bool) (next : Phase)
    (h : step phase (.install unchanged) = some next) :
    phase = .backedUp ∧ unchanged = true := by
  simp only [step] at h
  split at h <;> simp_all

theorem same_build_installation_requires_released_store
    (phase : Phase) (unchanged : Bool) (next : Phase)
    (h : step phase (.installSameBuild unchanged) = some next) :
    (phase = .released ∨ phase = .backedUp) ∧ unchanged = true := by
  simp only [step] at h
  split at h <;> simp_all

/-- Selecting the install action from update intent (`executableUpdate`) and
digest equality (`digestsMatch`). Only a reconfiguration that neither updates
the executable nor changes the build digest may use `installSameBuild`. -/
def isSameBuild (executableUpdate digestsMatch : Bool) : Bool :=
  !executableUpdate && digestsMatch

def installAction (executableUpdate digestsMatch unchanged : Bool) : Action :=
  if isSameBuild executableUpdate digestsMatch then .installSameBuild unchanged
  else .install unchanged

/-- A changed build (either `executableUpdate = true` or `digestsMatch = false`)
can reach `installed` ONLY through `backedUp` (cold backup required). -/
theorem changed_build_install_requires_cold_backup
    (phase : Phase) (executableUpdate digestsMatch unchanged : Bool) (next : Phase)
    (hchanged : executableUpdate = true ∨ digestsMatch = false)
    (hstep : step phase (installAction executableUpdate digestsMatch unchanged) = some next) :
    phase = .backedUp ∧ unchanged = true := by
  have hsb : isSameBuild executableUpdate digestsMatch = false := by
    rcases hchanged with h | h <;> simp [isSameBuild, h]
  simp only [installAction, hsb, Bool.false_eq_true, ↓reduceIte] at hstep
  exact installation_requires_cold_backup phase unchanged next hstep

/-- Installing the identical build without a cold backup remains restorable
even after exposure, because no schema/store migration occurred. -/
theorem installSameBuild_restorable_after_exposure
    (phase : Phase) (unchanged : Bool) (next : Phase)
    (h : step phase (.installSameBuild unchanged) = some next) :
    canRestore next true true = true := by
  simp only [step] at h
  split at h
  · cases h
    rfl
  · cases h

/-- How many finished (`healthy` or `failed`) service-update directories a home
retains full cold-backup payloads for beyond any active operation, the current
operation, and the operation whose staged executable the installed service
currently runs. Heavy payloads (`backup/` and staged executables) are pruned
while `plan.json` and `receipt.json` are always preserved so CLI idempotency
keys remain intact. -/
def finishedUpdateLimit : Nat := 2

inductive UpdateRetentionStatus where
  | active
  | finished
  | abandonedUnlocked
  deriving DecidableEq, Repr

structure UpdateEntry where
  id : Nat
  status : UpdateRetentionStatus
  deriving DecidableEq, Repr

/-- Action for an update directory during payload pruning: either keep all
files or prune heavy payloads (`backup/`, staged binary/app) while preserving
`plan.json` and `receipt.json`. -/
inductive PrunePayloadAction where
  | keepAll
  | prunePayloadsKeepReceipts
  deriving DecidableEq, Repr

/-- Finite-domain classification of a service-update directory's retention
status from its receipt `phase`, whether its pre-acceptance deadline has
expired, and whether `helper.lock` is currently unlocked. Only pre-acceptance
phases (`staged`, `registered`) can ever become `abandonedUnlocked`; resumable
accepted operations (`accepted`..=`installed`) remain `active` so pruning can
never delete their payloads or leave `reject_pending` deadlocked. -/
def classifyUpdateStatus (phase : Phase) (expired unlocked : Bool) : UpdateRetentionStatus :=
  match phase with
  | .healthy | .failed => .finished
  | .staged | .registered =>
      if expired && unlocked then .abandonedUnlocked else .active
  | .accepted | .retired | .released | .backedUp | .installed => .active

theorem accepted_or_later_nonterminal_is_never_abandoned (phase : Phase)
    (expired unlocked : Bool)
    (h : phase = .accepted ∨ phase = .retired ∨ phase = .released ∨
         phase = .backedUp ∨ phase = .installed) :
    classifyUpdateStatus phase expired unlocked = .active := by
  rcases h with rfl | rfl | rfl | rfl | rfl <;> rfl

/-- Finite-domain per-entry payload pruning decision. Fails closed whenever
`inUseKnown = false` and never prunes `active`, `current`, `inUse`, or a
finished operation within the retention limit. -/
def pruneEntryDecision (status : UpdateRetentionStatus)
    (isCurrent isInUse inUseKnown withinFinishedLimit : Bool) : PrunePayloadAction :=
  if !inUseKnown || status == .active || isCurrent || isInUse ||
      (status == .finished && withinFinishedLimit) then
    .keepAll
  else
    .prunePayloadsKeepReceipts

/-- Finite-domain install transition selected from `(executableUpdate,
digestsMatch, unchanged)`. -/
def installSelectedStep (phase : Phase) (executableUpdate digestsMatch unchanged : Bool) :
    Option Phase :=
  step phase (installAction executableUpdate digestsMatch unchanged)

/-- Given service-update operation directories ordered newest first and whether
the live installed executable (`inUse`) was reliably resolved (`inUseKnown`),
return the IDs whose full payloads are retained. When `inUseKnown = false`
(fail closed), every entry keeps its payloads. Active operations, `current`,
`inUse`, and at most `limit` newest finished operations keep their payloads;
older finished and unlocked abandoned operations have only their heavy payloads
pruned while retaining `plan.json` and `receipt.json`. -/
def retainedUpdatesWithin (limit : Nat) (newestFirst : List UpdateEntry)
    (current inUse : Option Nat) (inUseKnown : Bool) : List Nat :=
  if !inUseKnown then
    newestFirst.map (·.id)
  else
    let finished := newestFirst.filter fun entry => entry.status == .finished
    let keptNewestFinished := (finished.take limit).map (·.id)
    (newestFirst.filter fun entry =>
      pruneEntryDecision entry.status
        (current == some entry.id)
        (inUse == some entry.id)
        true
        (keptNewestFinished.contains entry.id) == .keepAll).map (·.id)

def retainedUpdates (newestFirst : List UpdateEntry) (current inUse : Option Nat)
    (inUseKnown : Bool) : List Nat :=
  retainedUpdatesWithin finishedUpdateLimit newestFirst current inUse inUseKnown

def pruneAction (limit : Nat) (newestFirst : List UpdateEntry) (current inUse : Option Nat)
    (inUseKnown : Bool) (id : Nat) : PrunePayloadAction :=
  if (retainedUpdatesWithin limit newestFirst current inUse inUseKnown).contains id then
    .keepAll
  else
    .prunePayloadsKeepReceipts

theorem unknown_in_use_prunes_nothing (limit : Nat) (entries : List UpdateEntry)
    (current inUse : Option Nat) :
    retainedUpdatesWithin limit entries current inUse false = entries.map (·.id) := by
  simp [retainedUpdatesWithin]

theorem active_update_is_always_retained (limit : Nat) (entries : List UpdateEntry)
    (current inUse : Option Nat) (inUseKnown : Bool) (entry : UpdateEntry)
    (hmem : entry ∈ entries) (hactive : entry.status = .active) :
    entry.id ∈ retainedUpdatesWithin limit entries current inUse inUseKnown := by
  cases inUseKnown
  · simp only [retainedUpdatesWithin, Bool.not_false, ↓reduceIte, List.mem_map]
    exact ⟨entry, hmem, rfl⟩
  · simp only [retainedUpdatesWithin, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
      List.mem_map, List.mem_filter]
    exact ⟨entry, ⟨hmem, by simp [pruneEntryDecision, hactive]⟩, rfl⟩

theorem in_use_update_is_always_retained (limit : Nat) (entries : List UpdateEntry)
    (current : Option Nat) (inUseKnown : Bool) (entry : UpdateEntry) (hmem : entry ∈ entries) :
    entry.id ∈ retainedUpdatesWithin limit entries current (some entry.id) inUseKnown := by
  cases inUseKnown
  · simp only [retainedUpdatesWithin, Bool.not_false, ↓reduceIte, List.mem_map]
    exact ⟨entry, hmem, rfl⟩
  · simp only [retainedUpdatesWithin, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
      List.mem_map, List.mem_filter]
    exact ⟨entry, ⟨hmem, by simp [pruneEntryDecision]⟩, rfl⟩

theorem current_update_is_always_retained (limit : Nat) (entries : List UpdateEntry)
    (inUse : Option Nat) (inUseKnown : Bool) (entry : UpdateEntry) (hmem : entry ∈ entries) :
    entry.id ∈ retainedUpdatesWithin limit entries (some entry.id) inUse inUseKnown := by
  cases inUseKnown
  · simp only [retainedUpdatesWithin, Bool.not_false, ↓reduceIte, List.mem_map]
    exact ⟨entry, hmem, rfl⟩
  · simp only [retainedUpdatesWithin, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
      List.mem_map, List.mem_filter]
    exact ⟨entry, ⟨hmem, by simp [pruneEntryDecision]⟩, rfl⟩

private theorem filter_prefix_keys {α : Type} (f : α → Nat) :
    ∀ (n : Nat) (l : List α), (l.map f).Nodup →
      l.filter (fun x => ((l.take n).map f).contains (f x)) = l.take n
  | 0, l, _ => by simp
  | _ + 1, [], _ => by simp
  | n + 1, hd :: tl, hnd => by
      simp only [List.map_cons, List.nodup_cons] at hnd
      rcases hnd with ⟨hnotin, hnd_tl⟩
      simp only [List.take_succ_cons, List.map_cons, List.filter_cons,
        List.contains_cons, beq_self_eq_true, Bool.true_or, ↓reduceIte]
      congr 1
      have hcongr :
          tl.filter (fun x => (f x == f hd) || ((tl.take n).map f).contains (f x)) =
          tl.filter (fun x => ((tl.take n).map f).contains (f x)) := by
        apply List.filter_congr
        intro x hx
        have hne : f x ≠ f hd := fun heq => hnotin (List.mem_map.mpr ⟨x, hx, heq⟩)
        simp [bne_iff_ne, hne]
      rw [hcongr]
      exact filter_prefix_keys f n tl hnd_tl

/-- When `inUseKnown = true`, every entry is finished, IDs are distinct, and
neither `current` nor `inUse` pins an older entry, at most `limit` finished
update directories retain their heavy payloads. -/
theorem finished_updates_retained_bounded (limit : Nat) (entries : List UpdateEntry)
    (hfin : ∀ e ∈ entries, e.status = .finished)
    (hnodup : (entries.map (·.id)).Nodup) :
    (retainedUpdatesWithin limit entries none none true).length ≤ limit := by
  have hall : entries.filter (fun e => e.status == .finished) = entries :=
    List.filter_eq_self.mpr fun e he => by simp [hfin e he]
  have hfilt :
      (entries.filter fun entry =>
        pruneEntryDecision entry.status
          ((none : Option Nat) == some entry.id)
          ((none : Option Nat) == some entry.id)
          true
          (((entries.take limit).map (·.id)).contains entry.id) == .keepAll) =
      entries.filter (fun entry => ((entries.take limit).map (·.id)).contains entry.id) := by
    apply List.filter_congr
    intro e he
    cases hmem : ((entries.take limit).map (·.id)).contains e.id <;>
      simp [pruneEntryDecision, hfin e he, hmem]
  simp only [retainedUpdatesWithin, Bool.not_true, Bool.false_eq_true, ↓reduceIte, hall,
    hfilt, filter_prefix_keys (·.id) limit entries hnodup, List.length_map]
  exact List.length_take_le limit entries

theorem register_requires_lock_and_live_phase (caller : Registrant) (lockTaken : Bool)
    (phase : Phase) (h : helperRegistration caller lockTaken phase = .register) :
    lockTaken = true ∧ phase ≠ .healthy ∧ phase ≠ .failed := by
  cases caller <;> cases lockTaken <;> cases phase <;> simp_all [helperRegistration]

theorem status_registers_only_acknowledged_operations (lockTaken : Bool) (phase : Phase)
    (h : helperRegistration .status lockTaken phase = .register) :
    phase ≠ .staged ∧ phase ≠ .registered := by
  cases lockTaken <;> cases phase <;> simp_all [helperRegistration]

theorem status_takes_lock_only_where_it_registers (phase : Phase) :
    statusTakesLock phase = true ↔ helperRegistration .status true phase = .register := by
  cases phase <;> simp [statusTakesLock, helperRegistration]

theorem finished_phases_have_no_successor (action : Action) :
    step .healthy action = none ∧ step .failed action = none := by
  cases action <;> simp [step]
end RuntimeReconcile.UpdateHandoff
