---- MODULE ServiceUpdatePruneAndHandoff ----
\* lean: RuntimeReconcile.UpdateHandoff.classifyUpdateStatus, RuntimeReconcile.UpdateHandoff.pruneEntryDecision, RuntimeReconcile.UpdateHandoff.installSelectedStep
\* crates: gents-service, gents-protocol, gents
(***************************************************************************)
(* Concurrent service-update handoff (including same-build reconfiguration *)
(* via `installSelectedStep`) and payload-only pruning of finished or      *)
(* expired pre-acceptance update directories.                              *)
(*                                                                         *)
(* Pruning calls the Lean-generated `classifyUpdateStatus` and             *)
(* `pruneEntryDecision` tables directly: it MUST fail closed when the live *)
(* service executable (`inUse`) cannot be resolved, MUST keep `plan.json`  *)
(* and `receipt.json` intact for CLI idempotency, and MUST never prune an  *)
(* active/resumable (`accepted`..=`installed`) or `in_use` operation.      *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets, LeanDecision_RuntimeReconcile_UpdateHandoff

CONSTANTS
  FailClosedOnUnknownInUse,
  PreserveReceiptsOnPrune,
  ProtectActiveOps

Ops == {1, 2, 3}

VARIABLES
  phase,          \* [Ops -> {"staged", "registered", "accepted", "released", "installed", "healthy", "failed"}]
  expired,        \* [Ops -> BOOLEAN]
  lockHeld,       \* [Ops -> BOOLEAN]
  payloadPresent, \* [Ops -> BOOLEAN]
  receiptPresent, \* [Ops -> BOOLEAN]
  inUseOp,        \* 1..3: op whose staged binary the live service runs
  inUseKnown,     \* BOOLEAN: whether live service definition could be resolved
  liveBinaryLost,
  receiptLost,
  activePruned

vars == <<
  phase, expired, lockHeld, payloadPresent, receiptPresent, inUseOp, inUseKnown,
  liveBinaryLost, receiptLost, activePruned
>>

Init ==
  /\ phase = [o \in Ops |-> CASE o = 1 -> "healthy"
                              [] o = 2 -> "registered"
                              [] OTHER -> "released"]
  /\ expired = [o \in Ops |-> o = 2]
  /\ lockHeld = [o \in Ops |-> FALSE]
  /\ payloadPresent = [o \in Ops |-> TRUE]
  /\ receiptPresent = [o \in Ops |-> TRUE]
  /\ inUseOp = 1
  /\ inUseKnown \in BOOLEAN
  /\ liveBinaryLost = FALSE
  /\ receiptLost = FALSE
  /\ activePruned = FALSE

\* Helper acquires `helper.lock` for resumable op 3.
HelperAcquireLock ==
  /\ phase[3] = "released"
  /\ ~lockHeld[3]
  /\ lockHeld' = [lockHeld EXCEPT ![3] = TRUE]
  /\ UNCHANGED <<phase, expired, payloadPresent, receiptPresent, inUseOp, inUseKnown,
                 liveBinaryLost, receiptLost, activePruned>>

\* Op 3 advances via Lean `installSelectedStep` (same-build reconfiguration:
\* `released -> installed` without cold backup) and becomes the live service op.
AdvanceSameBuild ==
  /\ lockHeld[3]
  /\ LET nextPhase == installSelectedStep(phase[3], FALSE, TRUE, TRUE)
     IN /\ nextPhase # "none"
        /\ phase' = [phase EXCEPT ![3] = nextPhase]
        /\ inUseOp' = 3
        /\ UNCHANGED <<expired, lockHeld, payloadPresent, receiptPresent, inUseKnown,
                       liveBinaryLost, receiptLost, activePruned>>

FinishSameBuild ==
  /\ phase[3] = "installed"
  /\ phase' = [phase EXCEPT ![3] = "healthy"]
  /\ lockHeld' = [lockHeld EXCEPT ![3] = FALSE]
  /\ UNCHANGED <<expired, payloadPresent, receiptPresent, inUseOp, inUseKnown,
                 liveBinaryLost, receiptLost, activePruned>>

\* Pre-acceptance op 2 can also expire after staging/registration.
ExpirePreAcceptance ==
  /\ phase[2] \in {"staged", "registered"}
  /\ ~expired[2]
  /\ expired' = [expired EXCEPT ![2] = TRUE]
  /\ UNCHANGED <<phase, lockHeld, payloadPresent, receiptPresent, inUseOp, inUseKnown,
                 liveBinaryLost, receiptLost, activePruned>>

\* Pruning calls Lean `classifyUpdateStatus` and `pruneEntryDecision` directly.
\* Here `withinLimit` is FALSE for op 1 once op 3 finishes, modeling older
\* finished ops outside the retention window.
PruneOp(o) ==
  /\ payloadPresent[o]
  /\ ~lockHeld[o]
  /\ LET rawStatus == classifyUpdateStatus(phase[o], expired[o], ~lockHeld[o])
         status == IF ProtectActiveOps THEN rawStatus ELSE "finished"
         effectiveInUseKnown == IF FailClosedOnUnknownInUse THEN inUseKnown ELSE TRUE
         isInUse == (inUseKnown /\ o = inUseOp)
         withinLimit == FALSE
         action == pruneEntryDecision(status, FALSE, isInUse, effectiveInUseKnown, withinLimit)
     IN /\ action = "prune_payloads_keep_receipts"
        /\ payloadPresent' = [payloadPresent EXCEPT ![o] = FALSE]
        /\ receiptPresent' = IF PreserveReceiptsOnPrune
                               THEN receiptPresent
                               ELSE [receiptPresent EXCEPT ![o] = FALSE]
        /\ liveBinaryLost' = (liveBinaryLost \/ o = inUseOp)
        /\ receiptLost' = (receiptLost \/ ~PreserveReceiptsOnPrune)
        /\ activePruned' = (activePruned \/ rawStatus = "active")
        /\ UNCHANGED <<phase, expired, lockHeld, inUseOp, inUseKnown>>

Next ==
  \/ HelperAcquireLock
  \/ AdvanceSameBuild
  \/ FinishSameBuild
  \/ ExpirePreAcceptance
  \/ \E o \in Ops : PruneOp(o)

Spec == Init /\ [][Next]_vars

LiveExecutableNeverPruned == ~liveBinaryLost
ReceiptsAlwaysPreserved == ~receiptLost /\ \A o \in Ops : receiptPresent[o]
ActiveOperationNeverPruned == ~activePruned

====
