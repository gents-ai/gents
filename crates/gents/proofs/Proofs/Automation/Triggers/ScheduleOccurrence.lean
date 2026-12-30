import Proofs.ToolCalls.Triggers.Identity
import Proofs.Documents.ScheduleCadence
import Proofs.Store.TransactionFence

/-! One request per schedule occurrence.

A schedule tick fires the occurrence its Trigger's cursor (`next_run_at`) names
when that occurrence is due. The cursor is advanced by a write that runs after
the fire's dispatch, in its own task: it can lag past the next tick, fail, or be
lost with the process, and the next tick then offers the same occurrence again.
The cursor is therefore an optimization that keeps a tick from offering an
occurrence it already fired (`ScheduleCadence.cursor_fires_each_occurrence_once`
holds only when each fire's cursor write lands before the next tick reads); it is
not what makes an occurrence fire once.

What does is the occurrence's identity. A fire's request takes its request id,
session id and `retry_key` from (owner, trigger, occurrence) alone
(`identity`), the same derivation as a targeted schedule's receipt
(`Triggers.Durable.Identity` over the collection `Schedule` and the occurrence's
fire key). Materialization reads the request by its `(retry_key, _filed_underID)` unique
key in the occurrence's session, an equality on a composite unique key the store
validates like a read by id (`TransactionFence.Read.byUniqueKey`), and returns
the request it finds; otherwise it inserts the request under that session, and
`AgentRequest` has `@index(fields: ["retry_key", "_filed_underID"], unique: true)`,
so of two concurrent first dispatches of one occurrence the second commit aborts
and its rebuilt read finds the first
(`concurrent_dispatches_of_one_occurrence_are_fenced`), while no unrelated
session can squat the occurrence's `retry_key`. Whatever the cursor does, a
re-dispatched occurrence answers with its one request
(`no_occurrence_fires_twice`), and two occurrences never share a request
(`different_occurrences_never_collide`).

External premise: the occurrence is the cursor value the tick found due, as
persisted; the source writes every advanced value in one RFC 3339 rendering
(seconds, `Z`), so distinct instants are distinct strings. -/

namespace Triggers.ScheduleOccurrence

open Triggers.Durable

/-- `durable_fire_key("schedule", [trigger, occurrence])`. -/
def occurrenceKey (trigger occurrence : String) : String :=
  "8:schedule:" ++ (component trigger ++ (":" ++ component occurrence))

def identity (owner trigger occurrence : String) : Identity :=
  ⟨owner, trigger, "Schedule", occurrenceKey trigger occurrence⟩

def retryKey (owner trigger occurrence : String) : String :=
  (identity owner trigger occurrence).key

def requestId (owner trigger occurrence : String) : String :=
  (identity owner trigger occurrence).requestId

def sessionId (owner trigger occurrence : String) : String :=
  (identity owner trigger occurrence).sessionId

theorem occurrenceKey_injective (t t' o o' : String)
    (h : occurrenceKey t o = occurrenceKey t' o') : t = t' ∧ o = o' := by
  have hd := congrArg String.data h
  simp only [occurrenceKey, String.data_append] at hd
  have h1 : component t ++ (":" ++ component o) = component t' ++ (":" ++ component o') := by
    apply String.ext
    simp only [String.data_append]
    exact List.append_cancel_left hd
  obtain ⟨ht, h2⟩ := component_append_injective _ _ _ _ h1
  have h3 : component o = component o' := by
    apply String.ext
    have h4 := congrArg String.data h2
    simp only [String.data_append] at h4
    exact List.append_cancel_left h4
  exact ⟨ht, (component_append_injective o o' "" "" (by simpa using h3)).1⟩

theorem identity_injective {o t a o' t' a' : String}
    (h : identity o t a = identity o' t' a') : o = o' ∧ t = t' ∧ a = a' := by
  simp only [identity, Identity.mk.injEq] at h
  obtain ⟨ho, ht, -, hk⟩ := h
  exact ⟨ho, ht, (occurrenceKey_injective _ _ _ _ hk).2⟩

theorem retryKey_injective {o t a o' t' a' : String}
    (h : retryKey o t a = retryKey o' t' a') : o = o' ∧ t = t' ∧ a = a' :=
  identity_injective (Identity.key_injective h)

theorem requestId_injective {o t a o' t' a' : String}
    (h : requestId o t a = requestId o' t' a') : o = o' ∧ t = t' ∧ a = a' :=
  identity_injective (Identity.requestId_injective h)

/-- Two occurrences of one Trigger never share a request, a session or a
retry key. -/
theorem different_occurrences_never_collide (owner trigger a b : String) (h : a ≠ b) :
    retryKey owner trigger a ≠ retryKey owner trigger b ∧
      requestId owner trigger a ≠ requestId owner trigger b ∧
      sessionId owner trigger a ≠ sessionId owner trigger b :=
  ⟨fun e => h (retryKey_injective e).2.2, fun e => h (requestId_injective e).2.2,
    fun e => h (identity_injective (Identity.sessionId_injective e)).2.2⟩

/-- A persisted request, by the unique key it was found by and its id. -/
structure Row where
  retryKey : String
  requestId : String
  deriving DecidableEq, Repr

abbrev Store := List Row

inductive Outcome where
  | published (requestId : String)
  | replayed (requestId : String)
  deriving DecidableEq, Repr

def Outcome.requestId : Outcome → String
  | .published id => id
  | .replayed id => id

def Outcome.isReplay : Outcome → Bool
  | .published _ => false
  | .replayed _ => true

/-- One dispatch of an occurrence: the request its retry key finds, or a new
one under the occurrence's identity. -/
def materialize (store : Store) (owner trigger occurrence : String) : Store × Outcome :=
  match store.find? (fun row => row.retryKey == retryKey owner trigger occurrence) with
  | some row => (store, .replayed row.requestId)
  | none =>
      (⟨retryKey owner trigger occurrence, requestId owner trigger occurrence⟩ :: store,
        .published (requestId owner trigger occurrence))

/-- The dispatches a run makes, in order: any sequence of occurrences, each as
often as ticks, lagging or failed cursor writes and restarts offer it. -/
def dispatchOutcomes (owner trigger : String) : Store → List String → Store × List Outcome
  | store, [] => (store, [])
  | store, occurrence :: rest =>
      let step := materialize store owner trigger occurrence
      let after := dispatchOutcomes owner trigger step.1 rest
      (after.1, step.2 :: after.2)

theorem materialize_keeps_keys_unique (store : Store) (owner trigger occurrence : String)
    (h : (store.map Row.retryKey).Nodup) :
    ((materialize store owner trigger occurrence).1.map Row.retryKey).Nodup := by
  unfold materialize
  split
  · exact h
  · rename_i hfind
    rw [List.map_cons, List.nodup_cons]
    refine ⟨?_, h⟩
    intro hmem
    obtain ⟨r, hr, heq⟩ := List.mem_map.mp hmem
    have hnone := List.find?_eq_none.mp hfind r hr
    simp only [beq_iff_eq] at hnone
    exact hnone heq

theorem materialize_keeps_rows (store : Store) (owner trigger occurrence : String)
    (row : Row) (h : row ∈ store) : row ∈ (materialize store owner trigger occurrence).1 := by
  unfold materialize
  split
  · exact h
  · exact List.mem_cons_of_mem _ h

theorem materialize_holds_the_occurrence (store : Store) (owner trigger occurrence : String) :
    ∃ row ∈ (materialize store owner trigger occurrence).1,
      row.retryKey = retryKey owner trigger occurrence := by
  unfold materialize
  split
  · rename_i row hfind
    refine ⟨row, List.mem_of_find?_eq_some hfind, ?_⟩
    have hp := List.find?_some hfind
    simpa using hp
  · exact ⟨_, List.mem_cons_self .., rfl⟩

theorem dispatchOutcomes_keeps_keys_unique (owner trigger : String) :
    ∀ (dispatches : List String) (store : Store), (store.map Row.retryKey).Nodup →
      ((dispatchOutcomes owner trigger store dispatches).1.map Row.retryKey).Nodup := by
  intro dispatches
  induction dispatches with
  | nil => intro store h; exact h
  | cons occurrence rest ih =>
    intro store h
    exact ih _ (materialize_keeps_keys_unique store owner trigger occurrence h)

theorem dispatchOutcomes_keeps_rows (owner trigger : String) :
    ∀ (dispatches : List String) (store : Store) (row : Row), row ∈ store →
      row ∈ (dispatchOutcomes owner trigger store dispatches).1 := by
  intro dispatches
  induction dispatches with
  | nil => intro store row h; exact h
  | cons occurrence rest ih =>
    intro store row h
    exact ih _ row (materialize_keeps_rows store owner trigger occurrence row h)

theorem dispatchOutcomes_holds_every_dispatch (owner trigger : String) :
    ∀ (dispatches : List String) (store : Store), ∀ occurrence ∈ dispatches,
      ∃ row ∈ (dispatchOutcomes owner trigger store dispatches).1,
        row.retryKey = retryKey owner trigger occurrence := by
  intro dispatches
  induction dispatches with
  | nil => intro store occurrence h; simp at h
  | cons first rest ih =>
    intro store occurrence h
    rcases List.mem_cons.mp h with h | h
    · subst h
      obtain ⟨row, hrow, hkey⟩ := materialize_holds_the_occurrence store owner trigger occurrence
      exact ⟨row, dispatchOutcomes_keeps_rows owner trigger rest _ row hrow, hkey⟩
    · exact ih _ occurrence h

/-- No occurrence fires twice, whatever the cursor does: after any sequence of
dispatches, repeated occurrences included, the requests' retry keys are
distinct (so each occurrence holds at most one request, by
`retryKey_injective`) and every dispatched occurrence holds its request. -/
theorem no_occurrence_fires_twice (owner trigger : String) (dispatches : List String) :
    ((dispatchOutcomes owner trigger [] dispatches).1.map Row.retryKey).Nodup ∧
      ∀ occurrence ∈ dispatches, ∃ row ∈ (dispatchOutcomes owner trigger [] dispatches).1,
        row.retryKey = retryKey owner trigger occurrence :=
  ⟨dispatchOutcomes_keeps_keys_unique owner trigger dispatches [] List.nodup_nil,
    dispatchOutcomes_holds_every_dispatch owner trigger dispatches []⟩

/-- A first dispatch that finds no request inserts the occurrence's retry key
under the unique index; two of them running at once are fenced, so the second
commit aborts and its rebuilt read finds the first's request (`materialize`). -/
def publishFootprint (doc : TransactionFence.Doc) (key : TransactionFence.UniqueValue) :
    TransactionFence.Footprint :=
  TransactionFence.arrival doc [key]

theorem concurrent_dispatches_of_one_occurrence_are_fenced (first second : TransactionFence.Doc)
    (key : TransactionFence.UniqueValue) :
    TransactionFence.fencedAgainst (publishFootprint second key) (publishFootprint first key) =
      true :=
  TransactionFence.a_unique_index_fences_twin_arrivals second first key

/-- Catch-up after an outage cannot collide: the occurrences a cadence offers
from one cursor are distinct (`ScheduleCadence.cursor_fires_each_occurrence_once`), and
distinct occurrences take distinct retry keys. An interval cadence offers every
missed occurrence (`late_interval_ticks_catch_up_every_occurrence`); a cron
cadence offers the due one and moves past the tick
(`late_latest_only_tick_skips_missed_occurrences`). -/
theorem offered_occurrences_never_collide (owner trigger : String) (render : Nat → String)
    (render_injective : Function.Injective render) (next : Nat → Nat)
    (policy : ScheduleCadence.MissedRunPolicy) (increasing : ∀ t, t < next t)
    (ticks : List Nat) (due : Nat) :
    ((ScheduleCadence.fires next policy due ticks).map
      (fun t => retryKey owner trigger (render t))).Nodup :=
  List.Nodup.map (f := fun t => retryKey owner trigger (render t))
    (by intro a b h; exact render_injective (retryKey_injective h).2.2)
    (ScheduleCadence.cursor_fires_each_occurrence_once next policy increasing ticks due)

inductive CursorPollAction where
  /-- Query `Trigger.next_run_at` from the store. -/
  | loadCursor
  /-- Skip querying the store and wait for the in-flight advance to settle. -/
  | deferUntilAdvance
  deriving DecidableEq, Repr

/-- Whether a schedule tick queries the store for a Trigger's `next_run_at`
cursor or defers until its in-flight cursor advance settles.

Decision: while an advance write (`pending_advances`) for a Trigger is in
flight, a tick must not load `Trigger.next_run_at` from the store. Checking
`pending_advances` only after `load_trigger_next_run_at_batch` admits a TOCTOU
interleaving: the tick reads the pre-advance cursor `T0`, the advance task
commits `T1` (`last_status = "fired"`, `fire_count += 1`) and clears its
pending entry, and the tick resumes with its stale `T0`, re-emits `T0`,
receives `FireResult::Duplicate`, and spawns a second runtime write that
overwrites `Trigger.last_status` from `"fired"` to `"duplicate"`.
The interleaving is modeled in `tla/SchedulePendingAdvanceFence.tla`. -/
def cursorPollAction (hasPendingAdvance : Bool) : CursorPollAction :=
  if hasPendingAdvance then .deferUntilAdvance else .loadCursor

inductive BatchWakeAction where
  /-- Leave `cached_next_run_at` intact and do not wake. -/
  | ignore
  /-- Update `cached_next_run_at` without waking while an advance is in flight. -/
  | recordCacheOnly
  /-- Update `cached_next_run_at` and wake the schedule loop. -/
  | recordAndWake
  deriving DecidableEq, Repr

/-- How `ScheduleSource::should_wake_on_batch` handles a changed `Trigger` row
given whether an advance is in flight (`hasPendingAdvance`), whether the
observed `next_run_at` matches `cached_next_run_at` (`matchesCached`), and
whether it matches the in-flight advance's pre-advance occurrence
(`matchesPendingOccurrence`).

Decision: a cached match always ignores (`matchesCached` takes precedence).
While an advance is in flight, observing the pre-advance cursor `T0` (from a
concurrent write such as `Trigger.last_run`) also ignores so
`cached_next_run_at` stays on `T1` and the loop does not spuriously wake;
observing any other cursor records the new cache value without waking yet so
completion of the advance detects cache divergence and wakes promptly. When no
advance is in flight, any cursor differing from the cache updates the cache and
wakes the loop. -/
def batchWakeAction (hasPendingAdvance matchesCached matchesPendingOccurrence : Bool) :
    BatchWakeAction :=
  if matchesCached then .ignore
  else if hasPendingAdvance then
    if matchesPendingOccurrence then .ignore else .recordCacheOnly
  else .recordAndWake

theorem pending_advance_defers_cursor_load :
    cursorPollAction true = .deferUntilAdvance := rfl

theorem idle_trigger_loads_cursor :
    cursorPollAction false = .loadCursor := rfl

theorem pending_advance_never_wakes_on_batch (matchesCached matchesPendingOccurrence : Bool) :
    batchWakeAction true matchesCached matchesPendingOccurrence ≠ .recordAndWake := by
  cases matchesCached <;> cases matchesPendingOccurrence <;> decide

theorem pending_occurrence_does_not_clobber_cache (matchesCached : Bool) :
    batchWakeAction true matchesCached true = .ignore := by
  cases matchesCached <;> rfl

theorem idle_changed_cursor_wakes (matchesPendingOccurrence : Bool) :
    batchWakeAction false false matchesPendingOccurrence = .recordAndWake := by
  cases matchesPendingOccurrence <;> rfl

theorem cached_cursor_never_wakes (hasPendingAdvance matchesPendingOccurrence : Bool) :
    batchWakeAction hasPendingAdvance true matchesPendingOccurrence = .ignore := by
  cases hasPendingAdvance <;> cases matchesPendingOccurrence <;> rfl

theorem pending_external_edit_records_cache_only :
    batchWakeAction true false false = .recordCacheOnly := rfl

inductive OnceTriggerStatus where
  | fired
  | duplicate
  | other
  deriving DecidableEq, Repr

/-- Whether an automated trigger's availability check passes at request
admission when `ScheduleCadence::Once` self-disarms (`enabled = false`,
`next_run_at = null`, `last_fired_source_doc_id = request_id`) immediately on
request publication so a crash cannot re-fire it.

An enabled trigger always passes availability; a disabled trigger passes only
when it is a `schedule` trigger whose `Schedule` cadence is `once`, whose
cursor is cleared (`nextRunAtAbsent`), whose runtime status is `fired` or
`duplicate` (never `budget_exhausted` or unset), and whose stamped self-disarm
request ID matches the admitting request (`disarmedRequestMatches`). -/
def onceTriggerAvailability
    (triggerEnabled isScheduleKind nextRunAtAbsent : Bool)
    (status : OnceTriggerStatus)
    (scheduleIsOnce disarmedRequestMatches : Bool) : Bool :=
  triggerEnabled ||
    (isScheduleKind && nextRunAtAbsent &&
      (status == .fired || status == .duplicate) &&
      scheduleIsOnce && disarmedRequestMatches)

theorem disabled_non_schedule_denied
    (nextRunAtAbsent scheduleIsOnce disarmedRequestMatches : Bool)
    (status : OnceTriggerStatus) :
    onceTriggerAvailability false false nextRunAtAbsent status scheduleIsOnce
      disarmedRequestMatches = false := by
  cases status <;> rfl

theorem disabled_non_once_denied
    (isScheduleKind nextRunAtAbsent disarmedRequestMatches : Bool)
    (status : OnceTriggerStatus) :
    onceTriggerAvailability false isScheduleKind nextRunAtAbsent status false
      disarmedRequestMatches = false := by
  cases isScheduleKind <;> cases nextRunAtAbsent <;> cases status <;>
    cases disarmedRequestMatches <;> rfl

theorem disabled_other_status_denied
    (isScheduleKind nextRunAtAbsent scheduleIsOnce disarmedRequestMatches : Bool) :
    onceTriggerAvailability false isScheduleKind nextRunAtAbsent .other scheduleIsOnce
      disarmedRequestMatches = false := by
  cases isScheduleKind <;> cases nextRunAtAbsent <;> cases scheduleIsOnce <;>
    cases disarmedRequestMatches <;> rfl

theorem disabled_unmatched_request_denied
    (isScheduleKind nextRunAtAbsent scheduleIsOnce : Bool)
    (status : OnceTriggerStatus) :
    onceTriggerAvailability false isScheduleKind nextRunAtAbsent status scheduleIsOnce
      false = false := by
  cases isScheduleKind <;> cases nextRunAtAbsent <;> cases status <;>
    cases scheduleIsOnce <;> rfl

theorem disabled_with_cursor_denied
    (isScheduleKind scheduleIsOnce disarmedRequestMatches : Bool)
    (status : OnceTriggerStatus) :
    onceTriggerAvailability false isScheduleKind false status scheduleIsOnce
      disarmedRequestMatches = false := by
  cases isScheduleKind <;> cases status <;> cases scheduleIsOnce <;>
    cases disarmedRequestMatches <;> rfl

end Triggers.ScheduleOccurrence
