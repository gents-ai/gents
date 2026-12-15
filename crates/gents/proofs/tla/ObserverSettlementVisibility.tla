---- MODULE ObserverSettlementVisibility ----
\* lean: none
\* crates: gents-observe, gents
\* models: ObserverResync.settle, RuntimeConnectionObservation.observe
(***************************************************************************)
(* Concurrent visibility of a settled full node reload or refusal in       *)
(* `ObservedStores` (`observe.rs`, `observe/projection_store.rs`,          *)
(* `observe/remote.rs`).                                                   *)
(*                                                                         *)
(* Lean `ObserverResync.settle` models full-load publication and refusal   *)
(* as a single transition updating both the node's store rows and its      *)
(* connection status. In Rust, those live in `ObservedStore.state`         *)
(* (`stateLocked`), `ObservedStores.runtime_connections` (`connLocked`),   *)
(* and `ObserverMetrics.scope_reloads` (lock-free atomic), with one fleet  *)
(* watch channel (`fleetVersion`) waking `ObservedStores::subscribe()`.    *)
(*                                                                         *)
(* Before the fix (`Mode = "split_settlement"`), `observe.rs` published    *)
(* snapshot rows and notified `fleetVersion` first, incremented            *)
(* `scope_reloads`, and only then called `apply_settlement` to set         *)
(* `Connected` and notify `fleetVersion` again. On a multi-threaded        *)
(* executor, a reader waking on `stores.subscribe()` (such as              *)
(* `client_observation_tests::request_events_during_every_snapshot_load_   *)
(* still_publish` or `gents-desktop-bridge` snapshot projection) observed  *)
(* the new rows and `scope_reloads = 1` while `runtime_connection` was     *)
(* still `Connecting`. Likewise, `Refused` cleared rows and notified       *)
(* before setting `Refused`.                                               *)
(*                                                                         *)
(* The fixed design (`Mode = "atomic"`) holds both `stateLocked` and       *)
(* `connLocked` across the row update, status transition, and metric       *)
(* increment (two-phase locking), unlocks `connLocked` then `stateLocked`, *)
(* and then sends a single `fleetVersion` notice. Every concurrent reader  *)
(* order (`rows -> status`, `status -> rows/metric`, `metric -> rows/      *)
(* status`, and `stores.subscribe()` waiters) is linearizable.             *)
(*                                                                         *)
(* Broken modes remove one safeguard each:                                 *)
(*  - "split_settlement": pre-fix code (publish+notify, count, status).    *)
(*  - "separate_locks": defer notify to end, but release state lock before *)
(*    acquiring connection lock.                                           *)
(*  - "status_first": write status before rows without holding both locks. *)
(*  - "metrics_after_unlock": increment scope_reloads after unlocking.     *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
  Scenarios, \* subset of {"publish", "refuse"}
  Mode       \* "atomic" | "split_settlement" | "separate_locks"
             \* | "status_first" | "metrics_after_unlock"

ASSUME /\ Scenarios \subseteq {"publish", "refuse"}
       /\ Scenarios # {}
       /\ Mode \in {"atomic", "split_settlement", "separate_locks",
                    "status_first", "metrics_after_unlock"}

VARIABLES
  scenario,      \* "publish" | "refuse"
  rows,          \* "empty" | "fresh"
  status,        \* "connecting" | "connected" | "refused"
  scopeReloads,  \* 0..1
  fleetVersion,  \* 0..2
  stateLocked,   \* BOOLEAN: ObservedStore.state write lock held by observer
  connLocked,    \* BOOLEAN: ObservedStores.runtime_connections write lock held
  obsPc,         \* observer program counter
  \* Reader 1 (client_observation_tests): observes rows, then status & metric.
  rRowsPc, rRowsSeenStatus, rRowsSeenCount,
  \* Reader 2 (wait_for_connection callers): observes status, then rows & metric.
  rStatPc, rStatSeenRows, rStatSeenCount,
  \* Reader 3 (metric reader): observes scopeReloads = 1, then rows & status.
  rMetPc, rMetSeenRows, rMetSeenStatus,
  \* Reader 4 (stores.subscribe() waiter): wakes on fleetVersion, reads all three.
  rSubPc, rSubSeenVer, rSubRows, rSubStatus, rSubCount

obsVars == <<rows, status, scopeReloads, fleetVersion, stateLocked, connLocked, obsPc>>
rRowsVars == <<rRowsPc, rRowsSeenStatus, rRowsSeenCount>>
rStatVars == <<rStatPc, rStatSeenRows, rStatSeenCount>>
rMetVars == <<rMetPc, rMetSeenRows, rMetSeenStatus>>
rSubVars == <<rSubPc, rSubSeenVer, rSubRows, rSubStatus, rSubCount>>

vars == <<scenario, obsVars, rRowsVars, rStatVars, rMetVars, rSubVars>>

TargetRows == IF scenario = "publish" THEN "fresh" ELSE "empty"
TargetStatus == IF scenario = "publish" THEN "connected" ELSE "refused"

TypeOK ==
  /\ scenario \in Scenarios
  /\ rows \in {"empty", "fresh"}
  /\ status \in {"connecting", "connected", "refused"}
  /\ scopeReloads \in 0..1
  /\ fleetVersion \in 0..2
  /\ stateLocked \in BOOLEAN
  /\ connLocked \in BOOLEAN
  /\ obsPc \in {"start", "locked_state", "locked_both", "wrote_rows",
                "wrote_status", "counted", "unlocked_conn", "unlocked_state",
                "notified_rows", "counted_split", "locked_conn_only",
                "wrote_status_only", "unlocked_conn_only", "locked_state_after",
                "wrote_rows_after", "unlocked_state_after", "done"}
  /\ rRowsPc \in {"poll_rows", "read_status", "read_count", "done"}
  /\ rRowsSeenStatus \in {"none", "connecting", "connected", "refused"}
  /\ rRowsSeenCount \in 0..1
  /\ rStatPc \in {"poll_status", "read_rows", "read_count", "done"}
  /\ rStatSeenRows \in {"none", "empty", "fresh"}
  /\ rStatSeenCount \in 0..1
  /\ rMetPc \in {"poll_count", "read_rows", "read_status", "done"}
  /\ rMetSeenRows \in {"none", "empty", "fresh"}
  /\ rMetSeenStatus \in {"none", "connecting", "connected", "refused"}
  /\ rSubPc \in {"wait", "read_rows", "read_status", "read_count", "checked", "done"}
  /\ rSubSeenVer \in 0..2
  /\ rSubRows \in {"none", "empty", "fresh"}
  /\ rSubStatus \in {"none", "connecting", "connected", "refused"}
  /\ rSubCount \in 0..1

Init ==
  /\ scenario \in Scenarios
  /\ rows = IF scenario = "publish" THEN "empty" ELSE "fresh"
  /\ status = IF scenario = "publish" THEN "connecting" ELSE "connected"
  /\ scopeReloads = IF scenario = "publish" THEN 0 ELSE 1
  /\ fleetVersion = 0
  /\ stateLocked = FALSE
  /\ connLocked = FALSE
  /\ obsPc = "start"
  /\ rRowsPc = "poll_rows" /\ rRowsSeenStatus = "none" /\ rRowsSeenCount = 0
  /\ rStatPc = "poll_status" /\ rStatSeenRows = "none" /\ rStatSeenCount = 0
  /\ rMetPc = IF scenario = "publish" THEN "poll_count" ELSE "done"
  /\ rMetSeenRows = "none" /\ rMetSeenStatus = "none"
  /\ rSubPc = "wait" /\ rSubSeenVer = 0
  /\ rSubRows = "none" /\ rSubStatus = "none" /\ rSubCount = 0

ReaderUnchanged == UNCHANGED <<scenario, rRowsVars, rStatVars, rMetVars, rSubVars>>

(* ----------------- Observer: atomic (fixed two-lock design) ------------ *)

AtomicStep ==
  /\ Mode = "atomic"
  /\ \/ /\ obsPc = "start"
        /\ stateLocked' = TRUE /\ obsPc' = "locked_state"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, connLocked>>
     \/ /\ obsPc = "locked_state"
        /\ connLocked' = TRUE /\ obsPc' = "locked_both"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, stateLocked>>
     \/ /\ obsPc = "locked_both"
        /\ rows' = TargetRows /\ obsPc' = "wrote_rows"
        /\ UNCHANGED <<status, scopeReloads, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "wrote_rows"
        /\ status' = TargetStatus /\ obsPc' = "wrote_status"
        /\ UNCHANGED <<rows, scopeReloads, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "wrote_status"
        /\ scopeReloads' = IF scenario = "publish" THEN 1 ELSE scopeReloads
        /\ obsPc' = "counted"
        /\ UNCHANGED <<rows, status, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "counted"
        /\ connLocked' = FALSE /\ obsPc' = "unlocked_conn"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, stateLocked>>
     \/ /\ obsPc = "unlocked_conn"
        /\ stateLocked' = FALSE /\ obsPc' = "unlocked_state"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, connLocked>>
     \/ /\ obsPc = "unlocked_state"
        /\ fleetVersion' = fleetVersion + 1 /\ obsPc' = "done"
        /\ UNCHANGED <<rows, status, scopeReloads, stateLocked, connLocked>>
  /\ ReaderUnchanged

(* --------------- Observer: split_settlement (pre-fix bug) -------------- *)

SplitSettlementStep ==
  /\ Mode = "split_settlement"
  /\ \/ /\ obsPc = "start"
        /\ stateLocked' = TRUE /\ obsPc' = "locked_state"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, connLocked>>
     \/ /\ obsPc = "locked_state"
        /\ rows' = TargetRows /\ obsPc' = "wrote_rows"
        /\ UNCHANGED <<status, scopeReloads, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "wrote_rows"
        /\ stateLocked' = FALSE /\ obsPc' = "unlocked_state"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, connLocked>>
     \/ /\ obsPc = "unlocked_state"
        /\ fleetVersion' = fleetVersion + 1 /\ obsPc' = "notified_rows"
        /\ UNCHANGED <<rows, status, scopeReloads, stateLocked, connLocked>>
     \/ /\ obsPc = "notified_rows"
        /\ scopeReloads' = IF scenario = "publish" THEN 1 ELSE scopeReloads
        /\ obsPc' = "counted_split"
        /\ UNCHANGED <<rows, status, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "counted_split"
        /\ connLocked' = TRUE /\ obsPc' = "locked_conn_only"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, stateLocked>>
     \/ /\ obsPc = "locked_conn_only"
        /\ status' = TargetStatus /\ obsPc' = "wrote_status_only"
        /\ UNCHANGED <<rows, scopeReloads, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "wrote_status_only"
        /\ connLocked' = FALSE /\ obsPc' = "unlocked_conn_only"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, stateLocked>>
     \/ /\ obsPc = "unlocked_conn_only"
        /\ fleetVersion' = fleetVersion + 1 /\ obsPc' = "done"
        /\ UNCHANGED <<rows, status, scopeReloads, stateLocked, connLocked>>
  /\ ReaderUnchanged

(* -------- Observer: separate_locks (deferred notify, no 2PL) ----------- *)

SeparateLocksStep ==
  /\ Mode = "separate_locks"
  /\ \/ /\ obsPc = "start"
        /\ stateLocked' = TRUE /\ obsPc' = "locked_state"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, connLocked>>
     \/ /\ obsPc = "locked_state"
        /\ rows' = TargetRows /\ obsPc' = "wrote_rows"
        /\ UNCHANGED <<status, scopeReloads, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "wrote_rows"
        /\ stateLocked' = FALSE /\ obsPc' = "unlocked_state"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, connLocked>>
     \/ /\ obsPc = "unlocked_state"
        /\ connLocked' = TRUE /\ obsPc' = "locked_conn_only"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, stateLocked>>
     \/ /\ obsPc = "locked_conn_only"
        /\ status' = TargetStatus
        /\ scopeReloads' = IF scenario = "publish" THEN 1 ELSE scopeReloads
        /\ obsPc' = "wrote_status_only"
        /\ UNCHANGED <<rows, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "wrote_status_only"
        /\ connLocked' = FALSE /\ obsPc' = "unlocked_conn_only"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, stateLocked>>
     \/ /\ obsPc = "unlocked_conn_only"
        /\ fleetVersion' = fleetVersion + 1 /\ obsPc' = "done"
        /\ UNCHANGED <<rows, status, scopeReloads, stateLocked, connLocked>>
  /\ ReaderUnchanged

(* --------- Observer: status_first (naive reversal without 2PL) --------- *)

StatusFirstStep ==
  /\ Mode = "status_first"
  /\ \/ /\ obsPc = "start"
        /\ connLocked' = TRUE /\ obsPc' = "locked_conn_only"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, stateLocked>>
     \/ /\ obsPc = "locked_conn_only"
        /\ status' = TargetStatus /\ obsPc' = "wrote_status_only"
        /\ UNCHANGED <<rows, scopeReloads, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "wrote_status_only"
        /\ connLocked' = FALSE /\ obsPc' = "unlocked_conn_only"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, stateLocked>>
     \/ /\ obsPc = "unlocked_conn_only"
        /\ stateLocked' = TRUE /\ obsPc' = "locked_state_after"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, connLocked>>
     \/ /\ obsPc = "locked_state_after"
        /\ rows' = TargetRows
        /\ scopeReloads' = IF scenario = "publish" THEN 1 ELSE scopeReloads
        /\ obsPc' = "wrote_rows_after"
        /\ UNCHANGED <<status, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "wrote_rows_after"
        /\ stateLocked' = FALSE /\ obsPc' = "unlocked_state_after"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, connLocked>>
     \/ /\ obsPc = "unlocked_state_after"
        /\ fleetVersion' = fleetVersion + 1 /\ obsPc' = "done"
        /\ UNCHANGED <<rows, status, scopeReloads, stateLocked, connLocked>>
  /\ ReaderUnchanged

(* --- Observer: metrics_after_unlock (2PL for rows/status, metric late) -- *)

MetricsAfterUnlockStep ==
  /\ Mode = "metrics_after_unlock"
  /\ \/ /\ obsPc = "start"
        /\ stateLocked' = TRUE /\ obsPc' = "locked_state"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, connLocked>>
     \/ /\ obsPc = "locked_state"
        /\ connLocked' = TRUE /\ obsPc' = "locked_both"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, stateLocked>>
     \/ /\ obsPc = "locked_both"
        /\ rows' = TargetRows /\ obsPc' = "wrote_rows"
        /\ UNCHANGED <<status, scopeReloads, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "wrote_rows"
        /\ status' = TargetStatus /\ obsPc' = "wrote_status"
        /\ UNCHANGED <<rows, scopeReloads, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "wrote_status"
        /\ connLocked' = FALSE /\ obsPc' = "unlocked_conn"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, stateLocked>>
     \/ /\ obsPc = "unlocked_conn"
        /\ stateLocked' = FALSE /\ obsPc' = "unlocked_state"
        /\ UNCHANGED <<rows, status, scopeReloads, fleetVersion, connLocked>>
     \/ /\ obsPc = "unlocked_state"
        /\ scopeReloads' = IF scenario = "publish" THEN 1 ELSE scopeReloads
        /\ obsPc' = "counted"
        /\ UNCHANGED <<rows, status, fleetVersion, stateLocked, connLocked>>
     \/ /\ obsPc = "counted"
        /\ fleetVersion' = fleetVersion + 1 /\ obsPc' = "done"
        /\ UNCHANGED <<rows, status, scopeReloads, stateLocked, connLocked>>
  /\ ReaderUnchanged

ObserverStep ==
  \/ AtomicStep
  \/ SplitSettlementStep
  \/ SeparateLocksStep
  \/ StatusFirstStep
  \/ MetricsAfterUnlockStep

(* ------------------------- Concurrent readers -------------------------- *)

ReaderRowsStep ==
  /\ \/ /\ rRowsPc = "poll_rows"
        /\ ~stateLocked /\ rows = TargetRows
        /\ rRowsPc' = "read_status"
        /\ UNCHANGED <<rRowsSeenStatus, rRowsSeenCount>>
     \/ /\ rRowsPc = "read_status"
        /\ ~connLocked
        /\ rRowsSeenStatus' = status
        /\ rRowsPc' = "read_count"
        /\ UNCHANGED rRowsSeenCount
     \/ /\ rRowsPc = "read_count"
        /\ rRowsSeenCount' = scopeReloads
        /\ rRowsPc' = "done"
        /\ UNCHANGED rRowsSeenStatus
  /\ UNCHANGED <<scenario, obsVars, rStatVars, rMetVars, rSubVars>>

ReaderStatusStep ==
  /\ \/ /\ rStatPc = "poll_status"
        /\ ~connLocked /\ status = TargetStatus
        /\ rStatPc' = "read_rows"
        /\ UNCHANGED <<rStatSeenRows, rStatSeenCount>>
     \/ /\ rStatPc = "read_rows"
        /\ ~stateLocked
        /\ rStatSeenRows' = rows
        /\ rStatPc' = "read_count"
        /\ UNCHANGED rStatSeenCount
     \/ /\ rStatPc = "read_count"
        /\ rStatSeenCount' = scopeReloads
        /\ rStatPc' = "done"
        /\ UNCHANGED rStatSeenRows
  /\ UNCHANGED <<scenario, obsVars, rRowsVars, rMetVars, rSubVars>>

ReaderMetricStep ==
  /\ \/ /\ rMetPc = "poll_count"
        /\ scopeReloads = 1
        /\ rMetPc' = "read_rows"
        /\ UNCHANGED <<rMetSeenRows, rMetSeenStatus>>
     \/ /\ rMetPc = "read_rows"
        /\ ~stateLocked
        /\ rMetSeenRows' = rows
        /\ rMetPc' = "read_status"
        /\ UNCHANGED rMetSeenStatus
     \/ /\ rMetPc = "read_status"
        /\ ~connLocked
        /\ rMetSeenStatus' = status
        /\ rMetPc' = "done"
        /\ UNCHANGED rMetSeenRows
  /\ UNCHANGED <<scenario, obsVars, rRowsVars, rStatVars, rSubVars>>

ReaderSubStep ==
  /\ \/ /\ rSubPc = "wait"
        /\ fleetVersion > rSubSeenVer
        /\ rSubSeenVer' = fleetVersion
        /\ rSubPc' = "read_rows"
        /\ UNCHANGED <<rSubRows, rSubStatus, rSubCount>>
     \/ /\ rSubPc = "read_rows"
        /\ ~stateLocked
        /\ rSubRows' = rows
        /\ rSubPc' = "read_status"
        /\ UNCHANGED <<rSubSeenVer, rSubStatus, rSubCount>>
     \/ /\ rSubPc = "read_status"
        /\ ~connLocked
        /\ rSubStatus' = status
        /\ rSubPc' = "read_count"
        /\ UNCHANGED <<rSubSeenVer, rSubRows, rSubCount>>
     \/ /\ rSubPc = "read_count"
        /\ rSubCount' = scopeReloads
        /\ rSubPc' = "checked"
        /\ UNCHANGED <<rSubSeenVer, rSubRows, rSubStatus>>
     \/ /\ rSubPc = "checked"
        /\ IF rSubRows = TargetRows /\ rSubStatus = TargetStatus /\ rSubCount = 1
             THEN rSubPc' = "done"
             ELSE rSubPc' = "wait"
        /\ UNCHANGED <<rSubSeenVer, rSubRows, rSubStatus, rSubCount>>
  /\ UNCHANGED <<scenario, obsVars, rRowsVars, rStatVars, rMetVars>>

Next ==
  \/ ObserverStep
  \/ ReaderRowsStep
  \/ ReaderStatusStep
  \/ ReaderMetricStep
  \/ ReaderSubStep

Fairness ==
  /\ WF_vars(ObserverStep)
  /\ WF_vars(ReaderRowsStep)
  /\ WF_vars(ReaderStatusStep)
  /\ WF_vars(ReaderMetricStep)
  /\ WF_vars(ReaderSubStep)

Spec == Init /\ [][Next]_vars /\ Fairness

(* ----------------------------- Properties ------------------------------ *)

\* Witnessing published rows implies Connected status (exact CI failure).
RowsImpliesConnected ==
  (scenario = "publish" /\ rRowsPc \in {"read_count", "done"})
    => rRowsSeenStatus = "connected"

\* Witnessing published rows implies scope_reloads = 1.
RowsImpliesCounted ==
  (scenario = "publish" /\ rRowsPc = "done")
    => rRowsSeenCount = 1

\* Witnessing Connected implies published rows (`wait_for_connection` callers).
ConnectedImpliesRows ==
  (scenario = "publish" /\ rStatPc \in {"read_count", "done"})
    => rStatSeenRows = "fresh"

\* Witnessing Connected implies scope_reloads = 1 (`observe/tests.rs:2741`).
ConnectedImpliesCounted ==
  (scenario = "publish" /\ rStatPc = "done")
    => rStatSeenCount = 1

\* Witnessing scope_reloads = 1 implies published rows and Connected status.
CountedImpliesRowsAndConnected ==
  /\ (scenario = "publish" /\ rMetPc \in {"read_status", "done"})
       => rMetSeenRows = "fresh"
  /\ (scenario = "publish" /\ rMetPc = "done")
       => rMetSeenStatus = "connected"

\* Refusal never exposes cleared rows with Connected or Refused with stale rows.
RefusalConsistent ==
  /\ (scenario = "refuse" /\ rRowsPc \in {"read_count", "done"})
       => rRowsSeenStatus = "refused"
  /\ (scenario = "refuse" /\ rStatPc \in {"read_count", "done"})
       => rStatSeenRows = "empty"

\* A subscriber waking on `ObservedStores::subscribe()` never sees a torn frame.
NotifiedNoTornFrame ==
  rSubPc = "checked" =>
    /\ rSubRows = TargetRows
    /\ rSubStatus = TargetStatus
    /\ rSubCount = 1

\* Every reader eventually finishes observing the settled state.
AllReadersSettle ==
  <>(rRowsPc = "done" /\ rStatPc = "done" /\ rMetPc = "done" /\ rSubPc = "done")
====
