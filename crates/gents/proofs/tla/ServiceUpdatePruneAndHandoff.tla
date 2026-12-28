---- MODULE ServiceUpdatePruneAndHandoff ----
\* lean: RuntimeReconcile.UpdateHandoff.helperRegistration
\* crates: gents-service, gents-protocol, gents
\* models: RuntimeReconcile.UpdateHandoff.step, RuntimeReconcile.UpdateHandoff.canRestore, RuntimeReconcile.UpdateHandoff.retainedUpdatesWithin, RuntimeReconcile.UpdateHandoff.pruneAction
(***************************************************************************)
(* Concurrent service-update handoff (including same-build reconfiguration *)
(* via `installSameBuild`) and payload-only pruning of finished or         *)
(* abandoned unlocked update directories.                                  *)
(*                                                                         *)
(* Pruning MUST fail closed when the live service executable (`inUse`)     *)
(* cannot be resolved, MUST keep `plan.json` and `receipt.json` intact for *)
(* CLI idempotency on pruned finished operations, and MUST never prune an  *)
(* active/locked or in-use operation's executable or backup payload.       *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, LeanDecision_RuntimeReconcile_UpdateHandoff

CONSTANTS
  FailClosedOnUnknownInUse,
  PreserveReceiptsOnPrune,
  ProtectActiveOps

Ops == {1, 2, 3}

VARIABLES
  phase,          \* [Ops -> {"active", "released", "installed_same", "healthy", "failed", "abandoned"}]
  lockHeld,       \* [Ops -> BOOLEAN]
  payloadPresent, \* [Ops -> BOOLEAN]
  receiptPresent, \* [Ops -> BOOLEAN]
  inUseOp,        \* 1..3: op whose staged binary the live service runs
  inUseKnown,     \* BOOLEAN: whether live service definition could be resolved
  liveBinaryLost,
  receiptLost,
  activePruned

vars == <<
  phase, lockHeld, payloadPresent, receiptPresent, inUseOp, inUseKnown,
  liveBinaryLost, receiptLost, activePruned
>>

Init ==
  /\ phase = [o \in Ops |-> CASE o = 1 -> "healthy"
                              [] o = 2 -> "abandoned"
                              [] OTHER -> "active"]
  /\ lockHeld = [o \in Ops |-> FALSE]
  /\ payloadPresent = [o \in Ops |-> TRUE]
  /\ receiptPresent = [o \in Ops |-> TRUE]
  /\ inUseOp = 1
  /\ inUseKnown \in BOOLEAN
  /\ liveBinaryLost = FALSE
  /\ receiptLost = FALSE
  /\ activePruned = FALSE

\* Helper acquires `helper.lock` for an active (Registered/Accepted) operation.
HelperAcquireLock ==
  /\ phase[3] = "active"
  /\ ~lockHeld[3]
  /\ lockHeld' = [lockHeld EXCEPT ![3] = TRUE]
  /\ UNCHANGED <<phase, payloadPresent, receiptPresent, inUseOp, inUseKnown,
                 liveBinaryLost, receiptLost, activePruned>>

\* Op 3 can run a same-build reconfiguration (`released -> installed_same -> healthy`).
AdvanceSameBuild ==
  /\ phase[3] = "active"
  /\ lockHeld[3]
  /\ helperRegistration("submitter", TRUE, "released") = "register"
  /\ phase' = [phase EXCEPT ![3] = "installed_same"]
  /\ UNCHANGED <<lockHeld, payloadPresent, receiptPresent, inUseOp, inUseKnown,
                 liveBinaryLost, receiptLost, activePruned>>

FinishSameBuild ==
  /\ phase[3] = "installed_same"
  /\ phase' = [phase EXCEPT ![3] = "healthy"]
  /\ lockHeld' = [lockHeld EXCEPT ![3] = FALSE]
  /\ UNCHANGED <<payloadPresent, receiptPresent, inUseOp, inUseKnown,
                 liveBinaryLost, receiptLost, activePruned>>

\* An active helper can crash and leave an unlocked abandoned directory.
HelperAbandon ==
  /\ phase[3] = "active"
  /\ lockHeld[3]
  /\ phase' = [phase EXCEPT ![3] = "abandoned"]
  /\ lockHeld' = [lockHeld EXCEPT ![3] = FALSE]
  /\ UNCHANGED <<payloadPresent, receiptPresent, inUseOp, inUseKnown,
                 liveBinaryLost, receiptLost, activePruned>>

\* Pruning evaluates whether op `o`'s heavy payloads may be reclaimed.
PruneOp(o) ==
  /\ payloadPresent[o]
  /\ ~lockHeld[o]
  /\ LET canPrune ==
           /\ (~FailClosedOnUnknownInUse \/ inUseKnown)
           /\ (~inUseKnown \/ o # inUseOp)
           /\ (~ProtectActiveOps \/ phase[o] \in {"healthy", "failed", "abandoned"})
     IN /\ canPrune
        /\ payloadPresent' = [payloadPresent EXCEPT ![o] = FALSE]
        /\ receiptPresent' = IF PreserveReceiptsOnPrune
                               THEN receiptPresent
                               ELSE [receiptPresent EXCEPT ![o] = FALSE]
        /\ liveBinaryLost' = (liveBinaryLost \/ o = inUseOp)
        /\ receiptLost' = (receiptLost \/ ~PreserveReceiptsOnPrune)
        /\ activePruned' = (activePruned \/ phase[o] \in {"active", "installed_same"})
        /\ UNCHANGED <<phase, lockHeld, inUseOp, inUseKnown>>

Next ==
  \/ HelperAcquireLock
  \/ AdvanceSameBuild
  \/ FinishSameBuild
  \/ HelperAbandon
  \/ \E o \in Ops : PruneOp(o)

Spec == Init /\ [][Next]_vars

LiveExecutableNeverPruned == ~liveBinaryLost
ReceiptsAlwaysPreserved == ~receiptLost /\ \A o \in Ops : receiptPresent[o]
ActiveOperationNeverPruned == ~activePruned

====
