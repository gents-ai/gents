---- MODULE AuxiliaryTasksWake ----
\* lean: none
\* crates: gents
(***************************************************************************)
(* `AuxiliaryTasks` (`crates/gents/src/runtime/agent/daemon/               *)
(* auxiliary_tasks.rs`) lets callers spawn background auxiliary work while *)
(* the daemon owns `join_next()` and drains every spawned task on `close`. *)
(*                                                                         *)
(* Actors and their atomic steps, from the code:                           *)
(*                                                                         *)
(* Spawner (`AuxiliaryTasks::spawn`): under `Mutex<Tasks>`, refuses new    *)
(* work once `closed`, inserts the task into `nuclei::task::JoinSet`       *)
(* (which pushes its slot into `JoinSet.shared.ready` without waking       *)
(* `JoinSet.shared.awaiter` and without polling the task's `Join` future   *)
(* yet), and wakes any parked joiner.                                      *)
(*                                                                         *)
(* Closer (`AuxiliaryTasks::close`): under `Mutex<Tasks>`, sets `closed`   *)
(* and wakes any parked joiner.                                            *)
(*                                                                         *)
(* Worker (`Finish(t)`): a spawned task finishes. Only if `poll_join_next` *)
(* already polled its `Join` handle (`watched[t]`) does its `SlotWake`     *)
(* push the slot to `ready` and wake `JoinSet.shared.awaiter`; otherwise   *)
(* no waker is registered on the task yet. No fairness on `Finish(t)`: an  *)
(* unfinished task (like `pending` in the regression test) may stay        *)
(* running indefinitely while another task finishes.                       *)
(*                                                                         *)
(* Joiner (`AuxiliaryTasks::join_next`): under `Mutex<Tasks>`, drains      *)
(* `ready` via `JoinSet::poll_join_next` (joining a `"done"` task, or      *)
(* registering `watched[t]` on a `"running"` task and remaining awake      *)
(* until `ready` empties), parks when `ready` is empty or `ActiveJobs` is  *)
(* empty while open, and returns `None` only when `closed` and             *)
(* `ActiveJobs = {}`.                                                      *)
(*                                                                         *)
(* Safeguards judged here:                                                 *)
(*  - `WakeOnSpawn`: `spawn` wakes a joiner parked inside `poll_join_next` *)
(*    (fixed: `Tasks.waiter: Option<Waker>` armed under `Mutex<Tasks>`;    *)
(*    broken: `Notify::notified()` created outside `poll_fn` and never     *)
(*    polled when `jobs` is non-empty).                                    *)
(*  - `WakeOnClose`: `close` wakes a joiner parked on an empty set.        *)
(*  - `DrainBeforeCloseNone`: `join_next` does not return `None` on        *)
(*    `closed` while spawned tasks remain unjoined.                        *)
(***************************************************************************)
EXTENDS FiniteSets

CONSTANTS
  Tasks,                \* finite set of auxiliary task identifiers
  WakeOnSpawn,          \* TRUE: spawn wakes waiter armed under Mutex<Tasks>
  WakeOnClose,          \* TRUE: close wakes waiter armed under Mutex<Tasks>
  DrainBeforeCloseNone  \* TRUE: join_next returns None only when jobs = {}

VARIABLES
  taskState,          \* [Tasks -> {"unspawned", "running", "done", "joined"}]
  ready,              \* subset of ActiveJobs currently in JoinSet.shared.ready
  watched,            \* [Tasks -> BOOLEAN] whether poll_join_next registered SlotWake
  closed,             \* Tasks.closed
  joinerAwake,        \* TRUE when joiner task is runnable
  waiterKind,         \* "none" | "empty_wait" | "poll_wait"
  changedPermit,      \* stored Notify permit when WakeOnSpawn = FALSE
  joinerReturnedNone  \* TRUE once join_next returned None

vars == <<taskState, ready, watched, closed, joinerAwake, waiterKind, changedPermit, joinerReturnedNone>>

ActiveJobs == {t \in Tasks : taskState[t] \in {"running", "done"}}

TypeOK ==
  /\ taskState \in [Tasks -> {"unspawned", "running", "done", "joined"}]
  /\ ready \subseteq ActiveJobs
  /\ watched \in [Tasks -> BOOLEAN]
  /\ closed \in BOOLEAN
  /\ joinerAwake \in BOOLEAN
  /\ waiterKind \in {"none", "empty_wait", "poll_wait"}
  /\ changedPermit \in BOOLEAN
  /\ joinerReturnedNone \in BOOLEAN

Init ==
  /\ taskState = [t \in Tasks |-> "unspawned"]
  /\ ready = {}
  /\ watched = [t \in Tasks |-> FALSE]
  /\ closed = FALSE
  /\ joinerAwake = TRUE
  /\ waiterKind = "none"
  /\ changedPermit = FALSE
  /\ joinerReturnedNone = FALSE

Spawn(t) ==
  /\ taskState[t] = "unspawned"
  /\ ~closed
  /\ taskState' = [taskState EXCEPT ![t] = "running"]
  /\ ready' = ready \cup {t}
  /\ watched' = [watched EXCEPT ![t] = FALSE]
  /\ IF WakeOnSpawn THEN
       /\ IF waiterKind \in {"empty_wait", "poll_wait"} THEN
            /\ joinerAwake' = TRUE
            /\ waiterKind' = "none"
          ELSE
            UNCHANGED <<joinerAwake, waiterKind>>
       /\ UNCHANGED changedPermit
     ELSE
       \* Broken Notify outside poll_fn: only wakes an empty_wait joiner;
       \* a joiner parked in poll_join_next never polled `changed`.
       IF waiterKind = "empty_wait" THEN
         /\ joinerAwake' = TRUE
         /\ waiterKind' = "none"
         /\ UNCHANGED changedPermit
       ELSE
         /\ changedPermit' = TRUE
         /\ UNCHANGED <<joinerAwake, waiterKind>>
  /\ UNCHANGED <<closed, joinerReturnedNone>>

Close ==
  /\ ~closed
  /\ closed' = TRUE
  /\ IF WakeOnClose THEN
       IF WakeOnSpawn THEN
         /\ IF waiterKind \in {"empty_wait", "poll_wait"} THEN
              /\ joinerAwake' = TRUE
              /\ waiterKind' = "none"
            ELSE
              UNCHANGED <<joinerAwake, waiterKind>>
         /\ UNCHANGED changedPermit
       ELSE
         IF waiterKind = "empty_wait" THEN
           /\ joinerAwake' = TRUE
           /\ waiterKind' = "none"
           /\ UNCHANGED changedPermit
         ELSE
           /\ changedPermit' = TRUE
           /\ UNCHANGED <<joinerAwake, waiterKind>>
     ELSE
       UNCHANGED <<joinerAwake, waiterKind, changedPermit>>
  /\ UNCHANGED <<taskState, ready, watched, joinerReturnedNone>>

Finish(t) ==
  /\ taskState[t] = "running"
  /\ taskState' = [taskState EXCEPT ![t] = "done"]
  /\ IF watched[t] THEN
       \* SlotWake::wake_by_ref pushes the slot to ready and wakes JoinSet.shared.awaiter.
       /\ ready' = ready \cup {t}
       /\ IF waiterKind = "poll_wait" THEN
            /\ joinerAwake' = TRUE
            /\ waiterKind' = "none"
          ELSE
            UNCHANGED <<joinerAwake, waiterKind>>
     ELSE
       \* Join handle was never polled, so no waker is registered on the task yet.
       UNCHANGED <<ready, joinerAwake, waiterKind>>
  /\ UNCHANGED <<watched, closed, changedPermit, joinerReturnedNone>>

JoinPollEmpty ==
  /\ joinerAwake
  /\ ~joinerReturnedNone
  /\ ActiveJobs = {}
  /\ IF closed THEN
       /\ joinerReturnedNone' = TRUE
       /\ joinerAwake' = FALSE
       /\ waiterKind' = "none"
       /\ UNCHANGED changedPermit
     ELSE IF ~WakeOnSpawn /\ changedPermit THEN
       /\ changedPermit' = FALSE
       /\ UNCHANGED <<joinerAwake, waiterKind, joinerReturnedNone>>
     ELSE
       /\ joinerAwake' = FALSE
       /\ waiterKind' = "empty_wait"
       /\ UNCHANGED <<changedPermit, joinerReturnedNone>>
  /\ UNCHANGED <<taskState, ready, watched, closed>>

JoinPollPrematureClose ==
  /\ joinerAwake
  /\ ~joinerReturnedNone
  /\ ActiveJobs # {}
  /\ closed
  /\ ~DrainBeforeCloseNone
  /\ joinerReturnedNone' = TRUE
  /\ joinerAwake' = FALSE
  /\ waiterKind' = "none"
  /\ UNCHANGED <<taskState, ready, watched, closed, changedPermit>>

JoinPollPop(t) ==
  /\ joinerAwake
  /\ ~joinerReturnedNone
  /\ ActiveJobs # {}
  /\ (~closed \/ DrainBeforeCloseNone)
  /\ t \in ready
  /\ ready' = ready \ {t}
  /\ IF taskState[t] = "done" THEN
       /\ taskState' = [taskState EXCEPT ![t] = "joined"]
       /\ UNCHANGED watched
     ELSE
       /\ watched' = [watched EXCEPT ![t] = TRUE]
       /\ UNCHANGED taskState
  \* JoinSet::poll_join_next stays runnable after popping (either returns Ready
  \* and caller loops, or self-wakes via cx.waker().wake_by_ref()).
  /\ joinerAwake' = TRUE
  /\ waiterKind' = "none"
  /\ UNCHANGED <<closed, changedPermit, joinerReturnedNone>>

JoinPollPark ==
  /\ joinerAwake
  /\ ~joinerReturnedNone
  /\ ActiveJobs # {}
  /\ (~closed \/ DrainBeforeCloseNone)
  /\ ready = {}
  /\ joinerAwake' = FALSE
  /\ waiterKind' = "poll_wait"
  /\ UNCHANGED <<taskState, ready, watched, closed, changedPermit, joinerReturnedNone>>

JoinPoll ==
  \/ JoinPollEmpty
  \/ JoinPollPrematureClose
  \/ \E t \in Tasks : JoinPollPop(t)
  \/ JoinPollPark

Next ==
  \/ \E t \in Tasks : Spawn(t)
  \/ Close
  \/ \E t \in Tasks : Finish(t)
  \/ JoinPoll

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(JoinPoll)

\* Safety: join_next returns None only once closed and every spawned task has been joined.
NoPrematureNone ==
  joinerReturnedNone => (closed /\ ActiveJobs = {})

\* Liveness: every finished task is eventually joined, even if another task stays running forever.
FinishedTaskEventuallyJoined ==
  \A t \in Tasks : (taskState[t] = "done") ~> (taskState[t] = "joined")

\* Liveness: once closed with no active tasks remaining, join_next eventually returns None.
CloseEventuallyCompletes ==
  (closed /\ ActiveJobs = {}) ~> joinerReturnedNone
====
