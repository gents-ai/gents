---- MODULE ChildLinkWake ----
\* lean: AccessWake.reach
\* crates: gents-store, gents-automation
EXTENDS LeanDecision_AccessWake, Integers

\* A session child on the node's own store and one watcher of its collection.
\* The child is created first; linking it to its session updates the row and
\* its access in one commit, and `auth_rev` moves after that commit. The
\* watcher samples `auth_rev`, then reads, and does not look again at a
\* document it found unreadable while `auth_rev` stands still.
\*
\* Safeguard, removed by its constant:
\*   DropOwnWake   a child link moves `auth_rev` without waking the watchers
\*                 of the child's collection.

CONSTANT DropOwnWake

WakesOwn == ~DropOwnWake /\ reach(FALSE) \in {"every_watcher", "collection_watchers"}

VARIABLES created, linked, rev, rowWake, accessWake, phase, sampledRev, sampled,
          suppressedAt, seen, fallback
vars == <<created, linked, rev, rowWake, accessWake, phase, sampledRev, sampled,
          suppressedAt, seen, fallback>>

Init ==
  /\ created = FALSE
  /\ linked = FALSE
  /\ rev = 0
  /\ rowWake = FALSE
  /\ accessWake = FALSE
  /\ phase = "waiting"
  /\ sampledRev = 0
  /\ sampled = FALSE
  /\ suppressedAt = -1
  /\ seen = FALSE
  /\ fallback = FALSE

Create ==
  /\ ~created
  /\ created' = TRUE
  /\ rowWake' = TRUE
  /\ UNCHANGED <<linked, rev, accessWake, phase, sampledRev, sampled, suppressedAt, seen, fallback>>

Link ==
  /\ created /\ ~linked
  /\ linked' = TRUE
  /\ rowWake' = TRUE
  /\ UNCHANGED <<created, rev, accessWake, phase, sampledRev, sampled, suppressedAt, seen, fallback>>

MoveRevision ==
  /\ linked /\ rev = 0
  /\ rev' = 1
  /\ accessWake' = (accessWake \/ WakesOwn)
  /\ UNCHANGED <<created, linked, rowWake, phase, sampledRev, sampled, suppressedAt, seen, fallback>>

SampleRevision ==
  /\ phase = "waiting"
  /\ rowWake \/ accessWake
  /\ rowWake' = FALSE
  /\ accessWake' = FALSE
  /\ sampledRev' = rev
  /\ phase' = IF suppressedAt = rev THEN "waiting" ELSE "sampled"
  /\ UNCHANGED <<created, linked, rev, sampled, suppressedAt, seen, fallback>>

OpenSnapshot ==
  /\ phase = "sampled"
  /\ sampled' = linked
  /\ phase' = "reading"
  /\ UNCHANGED <<created, linked, rev, rowWake, accessWake, sampledRev, suppressedAt, seen, fallback>>

Decide ==
  /\ phase = "reading"
  /\ seen' = (seen \/ sampled)
  /\ suppressedAt' = IF sampled THEN suppressedAt ELSE sampledRev
  /\ phase' = "waiting"
  /\ UNCHANGED <<created, linked, rev, rowWake, accessWake, sampledRev, sampled, fallback>>

Step == Create \/ Link \/ MoveRevision \/ SampleRevision \/ OpenSnapshot \/ Decide

\* The fallback fires only once nothing else can happen.
Fallback ==
  /\ ~ENABLED Step
  /\ ~seen
  /\ fallback' = TRUE
  /\ seen' = TRUE
  /\ UNCHANGED <<created, linked, rev, rowWake, accessWake, phase, sampledRev, sampled, suppressedAt>>

Next == Step \/ Fallback
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

\* The watcher sees the linked child without its fallback.
WokenByEvents == ~fallback
Seen == <> seen
====
