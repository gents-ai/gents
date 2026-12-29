---- MODULE PluginServiceOrphanSweep ----
\* lean: ToolPolicy.PluginServiceLifecycle.staleRunDirAction
\* crates: gents-plugin-exec, gents-session, gents
(***************************************************************************)
(* Pack-owned native service orphan reaping and diagnostic run-dir pruning *)
(* across daemon crash, OS PID/PGID reuse, and SIGTERM -> SIGKILL windows. *)
(*                                                                         *)
(* A daemon spawns a service in its own process group (`pid == pgid`),     *)
(* holds `.owner.lock` in `plugin-services/run-*`, and records the child's *)
(* `ProcessIdentity` (`pid`, `pgid`, OS start time) in the daemon-owned    *)
(* `HostRecordStore` outside the child's run dir. If the daemon crashes,   *)
(* the OS drops `.owner.lock` while the child may survive as an orphan or  *)
(* exit and have its PID reused by a foreign process. Startup sweep and    *)
(* diagnostic pruning both consult `staleRunDirAction`: they never touch a *)
(* locked dir, never signal a mismatched or unsafe process group, and      *)
(* never remove a run dir while its recorded orphan is still running.      *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_ToolPolicy_PluginServiceLifecycle

CONSTANTS
  RespectLock,
  VerifyIdentityAndGroup,
  PruneReapsOrphan

VARIABLES
  dirExists,
  lockHeld,
  recordExists,
  recordSafeGroup,
  procState,       \* "none" | "orphan" | "term_sent" | "reused_foreign"
  liveOwnerHit,
  foreignSignalled,
  deletedWhileOrphanAlive

vars == <<
  dirExists, lockHeld, recordExists, recordSafeGroup, procState,
  liveOwnerHit, foreignSignalled, deletedWhileOrphanAlive
>>

Init ==
  /\ dirExists = TRUE
  /\ lockHeld = TRUE
  /\ recordExists = TRUE
  /\ recordSafeGroup \in BOOLEAN
  /\ procState = "orphan"
  /\ liveOwnerHit = FALSE
  /\ foreignSignalled = FALSE
  /\ deletedWhileOrphanAlive = FALSE

\* Owning daemon crashes: kernel drops `.owner.lock`; child remains alive.
DaemonCrash ==
  /\ lockHeld
  /\ lockHeld' = FALSE
  /\ UNCHANGED <<dirExists, recordExists, recordSafeGroup, procState,
                 liveOwnerHit, foreignSignalled, deletedWhileOrphanAlive>>

\* Child exits naturally and OS either leaves the PID free or reuses it for an
\* unrelated foreign process (including during a SIGTERM -> SIGKILL window!).
ChildExitsOrPidReused ==
  /\ procState \in {"orphan", "term_sent"}
  /\ procState' \in {"none", "reused_foreign"}
  /\ UNCHANGED <<dirExists, lockHeld, recordExists, recordSafeGroup,
                 liveOwnerHit, foreignSignalled, deletedWhileOrphanAlive>>

EffectiveAction(lockAcquired, hasRec, matchesId, safeGrp) ==
  IF ~RespectLock
    THEN IF hasRec /\ matchesId /\ safeGrp
           THEN "terminate_process_and_remove"
           ELSE "remove_only"
  ELSE IF ~VerifyIdentityAndGroup
    THEN IF ~lockAcquired THEN "skip_locked"
         ELSE IF hasRec THEN "terminate_process_and_remove"
         ELSE "remove_only"
  ELSE staleRunDirAction(lockAcquired, hasRec, matchesId, safeGrp)

\* Step 1 of reaping an unlocked stale dir: send SIGTERM after checking action.
SweepSendTerm ==
  /\ dirExists
  /\ procState # "term_sent"
  /\ LET lockAcquired == ~lockHeld
         matchesId == (procState \in {"orphan", "term_sent"})
         action == EffectiveAction(lockAcquired, recordExists, matchesId, recordSafeGroup)
     IN /\ action = "terminate_process_and_remove"
        /\ liveOwnerHit' = (liveOwnerHit \/ lockHeld)
        /\ foreignSignalled' = (foreignSignalled \/ procState = "reused_foreign" \/ ~recordSafeGroup)
        /\ procState' = IF procState = "orphan" THEN "term_sent" ELSE procState
        /\ UNCHANGED <<dirExists, lockHeld, recordExists, recordSafeGroup, deletedWhileOrphanAlive>>

\* Step 2 of reaping: re-verify identity before SIGKILL (fixes SIGTERM->SIGKILL TOCTOU).
SweepFinishKillAndRemove ==
  /\ dirExists
  /\ procState = "term_sent"
  /\ LET lockAcquired == ~lockHeld
         matchesId == (procState \in {"orphan", "term_sent"})
         action == EffectiveAction(lockAcquired, recordExists, matchesId, recordSafeGroup)
     IN /\ lockAcquired
        /\ action = "terminate_process_and_remove"
        /\ procState' = "none"
        /\ dirExists' = FALSE
        /\ recordExists' = FALSE
        /\ foreignSignalled' = (foreignSignalled \/ ~recordSafeGroup)
        /\ UNCHANGED <<lockHeld, recordSafeGroup, liveOwnerHit, deletedWhileOrphanAlive>>

\* Reaping when SIGTERM caused exit and OS reused PID before SIGKILL:
\* re-verification observes mismatch and removes only the dir without signalling.
SweepRemoveAfterIdentityMismatch ==
  /\ dirExists
  /\ LET lockAcquired == ~lockHeld
         matchesId == (procState \in {"orphan", "term_sent"})
         action == EffectiveAction(lockAcquired, recordExists, matchesId, recordSafeGroup)
     IN /\ action = "remove_only"
        /\ liveOwnerHit' = (liveOwnerHit \/ lockHeld)
        /\ deletedWhileOrphanAlive' = (deletedWhileOrphanAlive \/ procState \in {"orphan", "term_sent"})
        /\ dirExists' = FALSE
        /\ recordExists' = FALSE
        /\ UNCHANGED <<lockHeld, recordSafeGroup, procState, foreignSignalled>>

\* Diagnostic run-dir pruning triggered after repeated startup/bind failures.
DiagnosticPrune ==
  /\ dirExists
  /\ ~lockHeld
  /\ IF PruneReapsOrphan
       THEN \* Must route through staleRunDirAction, never blind remove_dir_all!
            /\ procState \notin {"orphan", "term_sent"}
            /\ dirExists' = FALSE
            /\ recordExists' = FALSE
            /\ UNCHANGED deletedWhileOrphanAlive
       ELSE \* Broken variant: removes directory without reaping live orphan.
            /\ dirExists' = FALSE
            /\ deletedWhileOrphanAlive' = (deletedWhileOrphanAlive \/ procState \in {"orphan", "term_sent"})
            /\ UNCHANGED recordExists
  /\ UNCHANGED <<lockHeld, recordSafeGroup, procState, liveOwnerHit, foreignSignalled>>

Next ==
  \/ DaemonCrash
  \/ ChildExitsOrPidReused
  \/ SweepSendTerm
  \/ SweepFinishKillAndRemove
  \/ SweepRemoveAfterIdentityMismatch
  \/ DiagnosticPrune

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(SweepSendTerm)
  /\ WF_vars(SweepFinishKillAndRemove)
  /\ WF_vars(SweepRemoveAfterIdentityMismatch)

NoLiveOwnerInterrupted == ~liveOwnerHit
NoForeignProcessSignalled == ~foreignSignalled
NoRunDirDeletedWhileOrphanAlive == ~deletedWhileOrphanAlive
OrphanEventuallyReaped == (~lockHeld /\ recordSafeGroup) ~> (procState # "orphan")

====
