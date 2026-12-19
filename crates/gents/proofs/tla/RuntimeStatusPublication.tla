---- MODULE RuntimeStatusPublication ----
\* lean: none
\* crates: gents
(***************************************************************************)
(* A router terminal failure and an in-flight snapshot both write the      *)
(* NodeRuntime status row. The router latches failure before preparing its *)
(* readiness write, then publishes the status error. A snapshot may already *)
(* hold the router failure it read before waiting for the status lock; when *)
(* it later commits, an unfenced stale read clears the router error after  *)
(* the router published it.                                                *)
(*                                                                         *)
(* Actors and their atomic steps, from the code:                           *)
(*  - Snapshot: completes its readiness write, observes the router latch, *)
(*    waits for the status lock, then commits the row. With                 *)
(*    ReadLatchAtCommit, observing the latch is part of the locked commit. *)
(*  - Router: latches the terminal failure and publishes the error row.    *)
(*  - Observer: reaches a verdict once the row shows the failure.          *)
(*                                                                         *)
(* TerminalFailureVisible is the property the failing test waits on: once *)
(* both writers finish after a router failure, the status row names it.    *)
(* GREEN MCRuntimeStatusPublication. RED MCRuntimeStatusPublicationStale   *)
(* Latch takes the latch read before the status lock.                      *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
  ReadLatchAtCommit

VARIABLES
  latched,   \* router failure latch: "none" | "failed"
  phase,     \* snapshot writer: "idle" | "waiting" | "read" | "done"
  seen,      \* latch observed by a snapshot before the status lock
  row,       \* committed last_reconcile_error: "empty" | "failed"
  observer   \* status observer: "waiting" | "settled"

vars == <<latched, phase, seen, row, observer>>

Init ==
  /\ latched = "none"
  /\ phase = "idle"
  /\ seen = "none"
  /\ row = "empty"
  /\ observer = "waiting"

SnapshotStart ==
  /\ phase = "idle"
  /\ phase' = "waiting"
  /\ UNCHANGED <<latched, seen, row, observer>>

SnapshotReadLatch ==
  /\ ~ReadLatchAtCommit
  /\ phase = "waiting"
  /\ seen' = latched
  /\ phase' = "read"
  /\ UNCHANGED <<latched, row, observer>>

RouterFails ==
  /\ latched = "none"
  /\ latched' = "failed"
  /\ row' = "failed"
  /\ UNCHANGED <<phase, seen, observer>>

SnapshotCommits ==
  /\ IF ReadLatchAtCommit
       THEN phase = "waiting"
       ELSE phase = "read"
  /\ phase' = "done"
  /\ row' = IF (IF ReadLatchAtCommit THEN latched ELSE seen) = "failed"
              THEN "failed"
              ELSE "empty"
  /\ UNCHANGED <<latched, seen, observer>>

Observe ==
  /\ row = "failed" /\ observer = "waiting"
  /\ observer' = "settled"
  /\ UNCHANGED <<latched, phase, seen, row>>

Next == SnapshotStart \/ SnapshotReadLatch \/ RouterFails \/ SnapshotCommits \/ Observe

Spec == Init /\ [][Next]_vars /\ WF_vars(Observe)

TypeOK ==
  /\ latched \in {"none", "failed"}
  /\ phase \in {"idle", "waiting", "read", "done"}
  /\ seen \in {"none", "failed"}
  /\ row \in {"empty", "failed"}
  /\ observer \in {"waiting", "settled"}

TerminalFailureVisible ==
  (latched = "failed" /\ phase = "done") => (row = "failed")

ObserverSettles ==
  (latched = "failed" /\ phase = "done") ~> (observer = "settled")
====
