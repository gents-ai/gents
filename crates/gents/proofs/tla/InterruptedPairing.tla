---- MODULE InterruptedPairing ----
\* lean: DeviceList.withdrawInterruptedPairing, DeviceList.mayFinishInterruptedPairing
\* crates: gents-cli, gents-shared-home, gents-client-ops
EXTENDS LeanDecision_DeviceList, Naturals

\* The membership lock protects pairing and cleanup decisions, but finalized
\* enrollment can arrive after its worker released the lock. A withdrawal
\* reads the administrative sequence before checking voter certification; a
\* certification that intervenes consumes that sequence.
CONSTANTS RecordFirst, PreserveCertified, MembershipLock, SequenceFence, KeepFailedRollback, ResolvePendingAdd, KeepAmbiguousGrant
VARIABLES pending, listed, admitted, received, certified, stopped, reconciled,
          enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grantAttempted
vars == <<pending, listed, admitted, received, certified, stopped, reconciled,
          enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grantAttempted>>

Init ==
  /\ pending = FALSE /\ listed = FALSE /\ admitted = FALSE
  /\ received = FALSE /\ certified = FALSE /\ stopped = FALSE
  /\ reconciled = FALSE
  /\ enrolling = FALSE /\ reconciling = FALSE /\ inFlight = FALSE
  /\ sequence = 0 /\ removeSequence = 0 /\ mayRemove = FALSE /\ addInFlight = FALSE /\ grantAttempted = FALSE

Record ==
  /\ ~stopped /\ ~pending
  /\ pending' = TRUE
  /\ UNCHANGED <<listed, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grantAttempted>>

SubmitAdd ==
  /\ ~stopped /\ ~admitted /\ ~addInFlight /\ (pending \/ ~RecordFirst)
  /\ listed' = TRUE /\ addInFlight' = TRUE
  /\ UNCHANGED <<pending, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, grantAttempted>>

FinalizeAdd ==
  /\ addInFlight
  /\ admitted' = TRUE /\ addInFlight' = FALSE
  /\ UNCHANGED <<pending, listed, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, grantAttempted>>

RefuseAdd ==
  /\ addInFlight
  /\ addInFlight' = FALSE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, grantAttempted>>

\* Seal failure could not remove the finalized key. Its local entry must stay.
FailedRollback ==
  /\ admitted /\ ~received /\ ~stopped
  /\ listed' = IF KeepFailedRollback THEN listed ELSE FALSE
  /\ stopped' = TRUE
  /\ UNCHANGED <<pending, admitted, received, certified, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grantAttempted>>

AttemptGrant ==
  /\ admitted /\ listed /\ pending /\ ~stopped /\ ~grantAttempted
  /\ grantAttempted' = TRUE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight>>

Receive ==
  /\ admitted /\ listed /\ grantAttempted /\ ~received /\ ~stopped
  /\ received' = TRUE
  /\ UNCHANGED <<pending, listed, admitted, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grantAttempted>>

BeginEnroll ==
  /\ received /\ listed /\ admitted /\ ~certified /\ ~enrolling /\ ~inFlight
  /\ (~reconciling \/ ~MembershipLock)
  /\ enrolling' = TRUE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grantAttempted>>

SubmitEnroll ==
  /\ enrolling /\ ~inFlight /\ ~certified
  /\ inFlight' = TRUE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, sequence, removeSequence, mayRemove, addInFlight, grantAttempted>>

EndEnroll ==
  /\ enrolling
  /\ enrolling' = FALSE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grantAttempted>>

Certify ==
  /\ inFlight /\ admitted /\ ~certified
  /\ certified' = TRUE /\ sequence' = sequence + 1 /\ inFlight' = FALSE
  /\ UNCHANGED <<pending, listed, admitted, received, stopped, reconciled,
                 enrolling, reconciling, removeSequence, mayRemove, addInFlight, grantAttempted>>

Interrupt ==
  /\ ~stopped
  /\ stopped' = TRUE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grantAttempted>>

BeginReconcile ==
  /\ stopped /\ ~reconciled /\ ~reconciling
  /\ (~addInFlight \/ ~ResolvePendingAdd)
  /\ (~enrolling \/ ~MembershipLock)
  /\ reconciling' = TRUE /\ removeSequence' = sequence
  /\ mayRemove' = (pending /\ (withdrawInterruptedPairing(certified) \/ ~PreserveCertified))
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 enrolling, inFlight, sequence, addInFlight, grantAttempted>>

Reconcile ==
  /\ reconciling
  /\ LET removed == mayRemove /\ (removeSequence = sequence \/ ~SequenceFence)
     IN /\ admitted' = IF removed THEN FALSE ELSE admitted
        /\ LET canFinish == (mayFinishInterruptedPairing(grantAttempted) \/ ~KeepAmbiguousGrant)
           IN /\ listed' = IF removed /\ canFinish THEN FALSE ELSE listed
              /\ pending' = IF mayRemove /\ (~removed \/ ~canFinish) THEN pending ELSE FALSE
              /\ reconciled' = (~mayRemove \/ (removed /\ canFinish))
  /\ reconciling' = FALSE
  /\ UNCHANGED <<received, certified, stopped, enrolling, inFlight,
                 sequence, removeSequence, mayRemove, addInFlight, grantAttempted>>

Next == Record \/ SubmitAdd \/ FinalizeAdd \/ RefuseAdd \/ FailedRollback \/ AttemptGrant \/ Receive \/ BeginEnroll \/ SubmitEnroll
        \/ EndEnroll \/ Certify \/ Interrupt \/ BeginReconcile \/ Reconcile
Spec == Init /\ [][Next]_vars

Recoverable == reconciled => admitted = certified
CertifiedRetained == certified => admitted
ExclusiveChanges == ~(enrolling /\ reconciling)
RollbackRetainsKey == admitted => listed
GrantIntentRetained == (stopped /\ grantAttempted /\ ~certified) => pending
====
