---- MODULE TemplatePool ----
\* lean: none
\* crates: gents-store
(***************************************************************************)
(* Test processes share template homes on disk                             *)
(* (`gents-store/src/test_support/template_pool.rs`). The processes of one *)
(* test executable publish their slots under one directory `D` of a root   *)
(* that the processes of every executable share.                           *)
(*                                                                          *)
(* `Procs` run the executable `D` is named for. Each enters `D`            *)
(* (`hold_live`): under the root's collection lock it creates `D`, records *)
(* the executable in `owner.json` and takes a shared lock on `D/live`,     *)
(* which it holds until it exits. It then reads slot 0, and if the slot is *)
(* not published takes the slot's build lock, reads again, runs `create`   *)
(* in a staging directory and renames it into place (`build_slot`,         *)
(* `publish`).                                                              *)
(*                                                                          *)
(* The collector is a builder of another executable (`collect_stale`), at  *)
(* a time when the executable `D` is named for has been replaced, so that  *)
(* `D` is stale to it. Under the collection lock, if it gets it at once,   *)
(* it removes `D` unless a process holds `D/live`.                          *)
(*                                                                          *)
(* `NeverDeletesHeldDir`: `D` exists for as long as a process is between   *)
(* creating it and exiting. `SingleBuild`: `create` runs at most once      *)
(* while `D` exists. `NeverOverwritesPublished`: no publish replaces a     *)
(* published slot.                                                          *)
(*                                                                          *)
(* GREEN: every safeguard. RED: `UseGcLock = FALSE` (no collection lock:   *)
(* the collector judges `D` while a process is entering it),               *)
(* `UseSlotLock = FALSE` (no build lock: two processes build a cold slot), *)
(* `RefusePublished = FALSE` without the build lock (a publish removes the *)
(* slot it finds published).                                                *)
(***************************************************************************)

EXTENDS Naturals

CONSTANTS
  Procs,            \* processes of the executable `D` is named for
  UseGcLock,        \* entering and collecting take the root's collection lock
  UseSlotLock,      \* a builder takes the slot's build lock
  RefusePublished   \* a publish that finds the slot published fails

VARIABLES
  pc,             \* each process's next step
  cpc,            \* the collector's next step
  gcLock,         \* holder of the root's collection lock
  dirExists,      \* `D` exists
  ownerReady,     \* `D/owner.json` exists
  liveHolders,    \* processes holding a shared lock on `D/live`
  slotLock,       \* holder of the slot's build lock
  slotPublished,  \* `D/slot-0/READY` exists
  builds,         \* runs of `create` since `D` was created
  overwrote       \* a publish replaced a published slot

vars == <<pc, cpc, gcLock, dirExists, ownerReady, liveHolders, slotLock,
          slotPublished, builds, overwrote>>

None == "none"
Collector == "collector"

Entering == {"mkdir", "owner", "share", "entered"}
Building == {"read", "lock", "reread", "create", "publish", "using"}

TypeOK ==
  /\ pc \in [Procs -> {"start", "exited"} \cup Entering \cup Building]
  /\ cpc \in {"idle", "judge", "remove", "release"}
  /\ gcLock \in Procs \cup {Collector, None}
  /\ dirExists \in BOOLEAN
  /\ ownerReady \in BOOLEAN
  /\ liveHolders \subseteq Procs
  /\ slotLock \in Procs \cup {None}
  /\ slotPublished \in BOOLEAN
  /\ builds \in 0..2
  /\ overwrote \in BOOLEAN

Init ==
  /\ pc = [p \in Procs |-> "start"]
  /\ cpc = "idle"
  /\ gcLock = None
  /\ dirExists = FALSE
  /\ ownerReady = FALSE
  /\ liveHolders = {}
  /\ slotLock = None
  /\ slotPublished = FALSE
  /\ builds = 0
  /\ overwrote = FALSE

Step(p, from, to) == pc[p] = from /\ pc' = [pc EXCEPT ![p] = to]

\* `hold_live` waits for the collection lock.
Enter(p) ==
  /\ Step(p, "start", "mkdir")
  /\ IF UseGcLock THEN gcLock = None /\ gcLock' = p ELSE UNCHANGED gcLock
  /\ UNCHANGED <<cpc, dirExists, ownerReady, liveHolders, slotLock,
                 slotPublished, builds, overwrote>>

MakeDir(p) ==
  /\ Step(p, "mkdir", "owner")
  /\ dirExists' = TRUE
  /\ builds' = IF dirExists THEN builds ELSE 0
  /\ UNCHANGED <<cpc, gcLock, ownerReady, liveHolders, slotLock,
                 slotPublished, overwrote>>

\* `owner.json` is renamed into place, so it is whole or absent.
WriteOwner(p) ==
  /\ Step(p, "owner", "share")
  /\ ownerReady' = dirExists
  /\ UNCHANGED <<cpc, gcLock, dirExists, liveHolders, slotLock,
                 slotPublished, builds, overwrote>>

ShareLive(p) ==
  /\ Step(p, "share", "entered")
  /\ liveHolders' = liveHolders \cup {p}
  /\ UNCHANGED <<cpc, gcLock, dirExists, ownerReady, slotLock,
                 slotPublished, builds, overwrote>>

Entered(p) ==
  /\ Step(p, "entered", "read")
  /\ gcLock' = IF gcLock = p THEN None ELSE gcLock
  /\ UNCHANGED <<cpc, dirExists, ownerReady, liveHolders, slotLock,
                 slotPublished, builds, overwrote>>

\* The read no lock guards: a published slot is used as it is.
Read(p) ==
  /\ pc[p] = "read"
  /\ pc' = [pc EXCEPT ![p] = IF slotPublished THEN "using" ELSE "lock"]
  /\ UNCHANGED <<cpc, gcLock, dirExists, ownerReady, liveHolders, slotLock,
                 slotPublished, builds, overwrote>>

LockSlot(p) ==
  /\ Step(p, "lock", "reread")
  /\ IF UseSlotLock THEN slotLock = None /\ slotLock' = p ELSE UNCHANGED slotLock
  /\ UNCHANGED <<cpc, gcLock, dirExists, ownerReady, liveHolders,
                 slotPublished, builds, overwrote>>

Reread(p) ==
  /\ pc[p] = "reread"
  /\ pc' = [pc EXCEPT ![p] = IF slotPublished THEN "using" ELSE "create"]
  /\ slotLock' = IF slotPublished /\ slotLock = p THEN None ELSE slotLock
  /\ UNCHANGED <<cpc, gcLock, dirExists, ownerReady, liveHolders,
                 slotPublished, builds, overwrote>>

Create(p) ==
  /\ Step(p, "create", "publish")
  /\ builds' = builds + 1
  /\ UNCHANGED <<cpc, gcLock, dirExists, ownerReady, liveHolders, slotLock,
                 slotPublished, overwrote>>

Publish(p) ==
  /\ Step(p, "publish", "using")
  /\ slotPublished' = dirExists
  /\ overwrote' = (overwrote \/ (slotPublished /\ ~RefusePublished))
  /\ slotLock' = IF slotLock = p THEN None ELSE slotLock
  /\ UNCHANGED <<cpc, gcLock, dirExists, ownerReady, liveHolders, builds>>

\* The operating system releases the shared lock of a process that exits.
Exit(p) ==
  /\ Step(p, "using", "exited")
  /\ liveHolders' = liveHolders \ {p}
  /\ UNCHANGED <<cpc, gcLock, dirExists, ownerReady, slotLock,
                 slotPublished, builds, overwrote>>

\* `try_lock`: a collector that does not get the lock at once collects
\* nothing, which is no step of this model.
Collect ==
  /\ cpc = "idle"
  /\ cpc' = "judge"
  /\ IF UseGcLock THEN gcLock = None /\ gcLock' = Collector ELSE UNCHANGED gcLock
  /\ UNCHANGED <<pc, dirExists, ownerReady, liveHolders, slotLock,
                 slotPublished, builds, overwrote>>

\* `D` is stale to the collector with or without `owner.json`, so only a
\* holder of `D/live` keeps it.
Judge ==
  /\ cpc = "judge"
  /\ cpc' = IF dirExists /\ liveHolders = {} THEN "remove" ELSE "release"
  /\ UNCHANGED <<pc, gcLock, dirExists, ownerReady, liveHolders, slotLock,
                 slotPublished, builds, overwrote>>

Remove ==
  /\ cpc = "remove"
  /\ cpc' = "release"
  /\ dirExists' = FALSE
  /\ ownerReady' = FALSE
  /\ slotPublished' = FALSE
  /\ UNCHANGED <<pc, gcLock, liveHolders, slotLock, builds, overwrote>>

Release ==
  /\ cpc = "release"
  /\ cpc' = "idle"
  /\ gcLock' = IF gcLock = Collector THEN None ELSE gcLock
  /\ UNCHANGED <<pc, dirExists, ownerReady, liveHolders, slotLock,
                 slotPublished, builds, overwrote>>

Next ==
  \/ \E p \in Procs :
       \/ Enter(p) \/ MakeDir(p) \/ WriteOwner(p) \/ ShareLive(p) \/ Entered(p)
       \/ Read(p) \/ LockSlot(p) \/ Reread(p) \/ Create(p) \/ Publish(p)
       \/ Exit(p)
  \/ Collect \/ Judge \/ Remove \/ Release

Spec == Init /\ [][Next]_vars

NeverDeletesHeldDir ==
  \A p \in Procs : pc[p] \in (Entering \ {"mkdir"}) \cup Building => dirExists

SingleBuild == builds <= 1

NeverOverwritesPublished == ~overwrote

====
