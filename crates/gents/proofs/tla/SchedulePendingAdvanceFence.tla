---- MODULE SchedulePendingAdvanceFence ----
\* lean: Triggers.ScheduleOccurrence.cursorPollAction, Triggers.ScheduleOccurrence.batchWakeAction
\* crates: gents-automation
EXTENDS Naturals, FiniteSets, LeanDecision_Triggers_ScheduleOccurrence

(***************************************************************************)
(* ScheduleSource ticks and subscription batch wakes racing an in-flight   *)
(* cursor advance (`pending_advances`), a concurrent command Task run      *)
(* (`Trigger.last_run`), and an external cursor edit (`t2`).               *)
(*                                                                         *)
(* Actors and their real atomic steps from the code:                       *)
(*                                                                         *)
(* ScheduleSource (`triggers/engine/schedule_source.rs`):                  *)
(*   - `TickLoad`: checks `cursorPollAction(pendingAdvance)` before        *)
(*     calling `load_trigger_next_run_at_batch` (when `FenceBeforeLoad` is *)
(*     TRUE), or unconditionally loads `Trigger.next_run_at` first (when   *)
(*     FALSE, the pre-fix code).                                           *)
(*   - `TickCheckAndEmit`: checks `pending_advances` (needed only when     *)
(*     `FenceBeforeLoad` is FALSE) and emits `FireIntent` when due.        *)
(*   - `BatchWake`: `should_wake_on_batch` reads `Trigger.next_run_at` on  *)
(*     a `Trigger` change event and decides via `batchWakeAction` (when    *)
(*     `FenceBatchWake` is TRUE) or raw `observed # cached` (when FALSE).  *)
(*   - `AdvanceWake`: `advance_wake.notified()` wakes a sleeping loop when *)
(*     a completed advance finds `cached_next_run_at` diverged from `t1`.  *)
(*   - `TimerWake`: `wake_deadline` / `tick_every` wakes a sleeping loop.  *)
(*                                                                         *)
(* TriggerEngine (`triggers/engine/{mod,command}.rs`):                     *)
(*   - `Dispatch`: admits occurrence `t0` once in `command_runs.admitted`, *)
(*     spawns `CommandRunner`, and synchronously runs `on_result`, which   *)
(*     records `pending_advances`, updates `cached_next_run_at = t1`, and  *)
(*     spawns a `RuntimeWriter` task. A second dispatch of `t0` returns    *)
(*     `FireResult::Duplicate`, whose `on_result` spawns a second          *)
(*     `RuntimeWriter` with `last_status = "duplicate"` and no fire count  *)
(*     delta.                                                              *)
(*                                                                         *)
(* RuntimeWriter (`on_result` spawned task in `schedule_source.rs`):       *)
(*   - `WriterCommit`: commits `update_trigger_runtime_fields`             *)
(*     (`next_run_at = t1`, `last_status`, optional `fire_count += 1`).    *)
(*   - `WriterClearPending`: removes `pending_advances` and notifies       *)
(*     `advance_wake` when `cached_next_run_at` diverged from `t1`.        *)
(*                                                                         *)
(* CommandRunner (`run_command` in `command.rs`):                          *)
(*   - `CommandWriteRunning` / `CommandWriteFinished`: writes              *)
(*     `Trigger.last_run` without touching `next_run_at`, `last_status`,   *)
(*     or `fire_count`, queuing a `Trigger` change batch.                  *)
(*                                                                         *)
(* Operator (`ExternalEdit`):                                              *)
(*   - Writes a new `Trigger.next_run_at` (`t2`) after `t1` commits,       *)
(*     exercising `BatchWakeAction::RecordCacheOnly` and `advance_wake`.   *)
(*                                                                         *)
(* Safeguards judged here:                                                 *)
(*   - `FenceBeforeLoad`: check `pending_advances` before                  *)
(*     `load_trigger_next_run_at_batch`. Without it, Tick 2 reads stale    *)
(*     `t0` before Writer 1 commits, Writer 1 commits `"fired"` and clears *)
(*     `pending_advances`, and Tick 2 resumes with stale `t0`, re-emits    *)
(*     `t0`, receives `Duplicate`, and Writer 2 overwrites `last_status`   *)
(*     from `"fired"` to `"duplicate"` while `fire_count = 1`.             *)
(*   - `FenceBatchWake`: `should_wake_on_batch` ignores the pre-advance    *)
(*     cursor `t0` while an advance is in flight instead of clobbering     *)
(*     `cached_next_run_at` back to `t0` and spuriously waking the loop.   *)
(*   - `UseAdvanceWake`: clearing a pending advance notifies `advance_wake`*)
(*     when `cached_next_run_at` diverged (from an external edit during    *)
(*     the advance) so the deferred trigger is re-polled without waiting   *)
(*     for the fallback timer.                                             *)
(***************************************************************************)

CONSTANTS
  FenceBeforeLoad,
  FenceBatchWake,
  UseAdvanceWake

ASSUME /\ FenceBeforeLoad \in BOOLEAN
       /\ FenceBatchWake \in BOOLEAN
       /\ UseAdvanceWake \in BOOLEAN

Writers == {1, 2}

VARIABLES
  cursor,
  lastStatus,
  fireCount,
  lastRun,
  changeQueued,
  advanceWake,
  externalEdited,
  externalObserved,
  admitted,
  srcPc,
  sampledCursor,
  cachedCursor,
  pendingAdvance,
  pendingOcc,
  writers,
  nextWriter,
  cmdPc

vars == <<cursor, lastStatus, fireCount, lastRun, changeQueued, advanceWake,
          externalEdited, externalObserved, admitted, srcPc, sampledCursor,
          cachedCursor, pendingAdvance, pendingOcc, writers, nextWriter, cmdPc>>

TypeOK ==
  /\ cursor \in {"t0", "t1", "t2"}
  /\ lastStatus \in {"none", "fired", "duplicate"}
  /\ fireCount \in 0..2
  /\ lastRun \in {"none", "running", "finished"}
  /\ changeQueued \in BOOLEAN
  /\ advanceWake \in BOOLEAN
  /\ externalEdited \in BOOLEAN
  /\ externalObserved \in BOOLEAN
  /\ admitted \subseteq {"t0", "t1"}
  /\ srcPc \in {"idle", "loaded", "dispatched", "sleeping"}
  /\ sampledCursor \in {"none", "t0", "t1", "t2"}
  /\ cachedCursor \in {"none", "t0", "t1", "t2"}
  /\ pendingAdvance \in BOOLEAN
  /\ pendingOcc \in {"none", "t0"}
  /\ writers \in [Writers -> [phase : {"unused", "pending", "committed", "done"},
                              kind : {"none", "fired", "duplicate"}]]
  /\ nextWriter \in 1..3
  /\ cmdPc \in {"none", "spawned", "running", "finished"}

Init ==
  /\ cursor = "t0"
  /\ lastStatus = "none"
  /\ fireCount = 0
  /\ lastRun = "none"
  /\ changeQueued = FALSE
  /\ advanceWake = FALSE
  /\ externalEdited = FALSE
  /\ externalObserved = FALSE
  /\ admitted = {}
  /\ srcPc = "idle"
  /\ sampledCursor = "none"
  /\ cachedCursor = "none"
  /\ pendingAdvance = FALSE
  /\ pendingOcc = "none"
  /\ writers = [w \in Writers |-> [phase |-> "unused", kind |-> "none"]]
  /\ nextWriter = 1
  /\ cmdPc = "none"

TickLoad ==
  /\ srcPc = "idle"
  /\ IF FenceBeforeLoad /\ cursorPollAction(pendingAdvance) = "defer_until_advance"
       THEN /\ srcPc' = "sleeping"
            /\ sampledCursor' = "none"
            /\ UNCHANGED <<cachedCursor, externalObserved>>
       ELSE /\ srcPc' = "loaded"
            /\ sampledCursor' = cursor
            /\ cachedCursor' = cursor
            /\ externalObserved' = (externalObserved \/ cursor = "t2")
  /\ UNCHANGED <<cursor, lastStatus, fireCount, lastRun, changeQueued, advanceWake,
                 externalEdited, admitted, pendingAdvance, pendingOcc, writers,
                 nextWriter, cmdPc>>

TickCheckAndEmit ==
  /\ srcPc = "loaded"
  /\ IF pendingAdvance \/ sampledCursor # "t0"
       THEN /\ srcPc' = "sleeping"
            /\ sampledCursor' = "none"
       ELSE /\ srcPc' = "dispatched"
            /\ UNCHANGED sampledCursor
  /\ UNCHANGED <<cursor, lastStatus, fireCount, lastRun, changeQueued, advanceWake,
                 externalEdited, externalObserved, admitted, cachedCursor,
                 pendingAdvance, pendingOcc, writers, nextWriter, cmdPc>>

Dispatch ==
  /\ srcPc = "dispatched"
  /\ nextWriter <= 2
  /\ LET isDup == sampledCursor \in admitted
         kind == IF isDup THEN "duplicate" ELSE "fired"
     IN /\ admitted' = IF isDup THEN admitted ELSE admitted \cup {sampledCursor}
        /\ cmdPc' = IF isDup THEN cmdPc ELSE "spawned"
        /\ pendingAdvance' = TRUE
        /\ pendingOcc' = sampledCursor
        /\ cachedCursor' = "t1"
        /\ writers' = [writers EXCEPT ![nextWriter] = [phase |-> "pending", kind |-> kind]]
        /\ nextWriter' = nextWriter + 1
        /\ srcPc' = "idle"
        /\ sampledCursor' = "none"
  /\ UNCHANGED <<cursor, lastStatus, fireCount, lastRun, changeQueued, advanceWake,
                 externalEdited, externalObserved>>

WriterCommit(w) ==
  /\ writers[w].phase = "pending"
  /\ cursor' = "t1"
  /\ lastStatus' = writers[w].kind
  /\ fireCount' = IF writers[w].kind = "fired" THEN fireCount + 1 ELSE fireCount
  /\ changeQueued' = TRUE
  /\ writers' = [writers EXCEPT ![w].phase = "committed"]
  /\ UNCHANGED <<lastRun, advanceWake, externalEdited, externalObserved, admitted,
                 srcPc, sampledCursor, cachedCursor, pendingAdvance, pendingOcc,
                 nextWriter, cmdPc>>

WriterClearPending(w) ==
  /\ writers[w].phase = "committed"
  /\ writers' = [writers EXCEPT ![w].phase = "done"]
  /\ pendingAdvance' = FALSE
  /\ pendingOcc' = "none"
  /\ advanceWake' = (advanceWake \/ (UseAdvanceWake /\ cachedCursor # "t1"))
  /\ UNCHANGED <<cursor, lastStatus, fireCount, lastRun, changeQueued,
                 externalEdited, externalObserved, admitted, srcPc, sampledCursor,
                 cachedCursor, nextWriter, cmdPc>>

CommandWriteRunning ==
  /\ cmdPc = "spawned"
  /\ lastRun' = "running"
  /\ changeQueued' = TRUE
  /\ cmdPc' = "running"
  /\ UNCHANGED <<cursor, lastStatus, fireCount, advanceWake, externalEdited,
                 externalObserved, admitted, srcPc, sampledCursor, cachedCursor,
                 pendingAdvance, pendingOcc, writers, nextWriter>>

CommandWriteFinished ==
  /\ cmdPc = "running"
  /\ lastRun' = "finished"
  /\ changeQueued' = TRUE
  /\ cmdPc' = "finished"
  /\ UNCHANGED <<cursor, lastStatus, fireCount, advanceWake, externalEdited,
                 externalObserved, admitted, srcPc, sampledCursor, cachedCursor,
                 pendingAdvance, pendingOcc, writers, nextWriter>>

ExternalEdit ==
  /\ ~externalEdited
  /\ cursor = "t1"
  /\ cursor' = "t2"
  /\ externalEdited' = TRUE
  /\ changeQueued' = TRUE
  /\ UNCHANGED <<lastStatus, fireCount, lastRun, advanceWake, externalObserved,
                 admitted, srcPc, sampledCursor, cachedCursor, pendingAdvance,
                 pendingOcc, writers, nextWriter, cmdPc>>

BatchWake ==
  /\ srcPc = "sleeping"
  /\ changeQueued
  /\ changeQueued' = FALSE
  /\ IF FenceBatchWake
       THEN LET matchesCached == cursor = cachedCursor
                matchesPendingOcc == pendingAdvance /\ cursor = pendingOcc
                act == batchWakeAction(pendingAdvance, matchesCached, matchesPendingOcc)
            IN CASE act = "ignore" ->
                      UNCHANGED <<cachedCursor, srcPc>>
                 [] act = "record_cache_only" ->
                      /\ cachedCursor' = cursor
                      /\ UNCHANGED srcPc
                 [] act = "record_and_wake" ->
                      /\ cachedCursor' = cursor
                      /\ srcPc' = "idle"
       ELSE IF cursor = cachedCursor
              THEN UNCHANGED <<cachedCursor, srcPc>>
              ELSE /\ cachedCursor' = cursor
                   /\ srcPc' = "idle"
  /\ UNCHANGED <<cursor, lastStatus, fireCount, lastRun, advanceWake,
                 externalEdited, externalObserved, admitted, sampledCursor,
                 pendingAdvance, pendingOcc, writers, nextWriter, cmdPc>>

AdvanceWake ==
  /\ srcPc = "sleeping"
  /\ advanceWake
  /\ advanceWake' = FALSE
  /\ srcPc' = "idle"
  /\ UNCHANGED <<cursor, lastStatus, fireCount, lastRun, changeQueued,
                 externalEdited, externalObserved, admitted, sampledCursor,
                 cachedCursor, pendingAdvance, pendingOcc, writers, nextWriter,
                 cmdPc>>

TimerWake ==
  /\ srcPc = "sleeping"
  /\ srcPc' = "idle"
  /\ UNCHANGED <<cursor, lastStatus, fireCount, lastRun, changeQueued, advanceWake,
                 externalEdited, externalObserved, admitted, sampledCursor,
                 cachedCursor, pendingAdvance, pendingOcc, writers, nextWriter,
                 cmdPc>>

Next ==
  \/ TickLoad
  \/ TickCheckAndEmit
  \/ Dispatch
  \/ \E w \in Writers : WriterCommit(w) \/ WriterClearPending(w)
  \/ CommandWriteRunning
  \/ CommandWriteFinished
  \/ ExternalEdit
  \/ BatchWake
  \/ AdvanceWake
  \/ TimerWake

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(TickLoad)
  /\ WF_vars(TickCheckAndEmit)
  /\ WF_vars(Dispatch)
  /\ \A w \in Writers : WF_vars(WriterCommit(w)) /\ WF_vars(WriterClearPending(w))
  /\ WF_vars(CommandWriteRunning)
  /\ WF_vars(CommandWriteFinished)
  /\ WF_vars(BatchWake)
  /\ WF_vars(AdvanceWake)

\* Once a fire is counted, its status is not clobbered by a spurious duplicate.
FiredStatusPreserved ==
  fireCount = 1 => lastStatus = "fired"

\* No healthy single-occurrence fire produces a duplicate status write.
NoSpuriousDuplicate ==
  lastStatus # "duplicate"

\* While an advance from t0 is in flight, no batch or poll clobbers the cache back to t0.
CacheNeverClobberedByPendingOccurrence ==
  pendingAdvance => cachedCursor # "t0"

\* Progress: the command finishes, fire_count reaches 1, cursor advances, and status stays fired.
EventuallySettled ==
  <>(lastRun = "finished" /\ fireCount = 1 /\ lastStatus = "fired" /\ cursor \in {"t1", "t2"})

\* Progress: an external cursor edit (even while an advance is in flight) is eventually re-polled
\* without relying on the fallback timer.
ExternalEditObserved ==
  externalEdited ~> externalObserved

====
