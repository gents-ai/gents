---- MODULE InterruptedPairing ----
\* lean: DeviceList.withdrawInterruptedPairing, DeviceList.settleInterruptedGrant
\* crates: gents-cli, gents-shared-home, gents-client-ops
EXTENDS LeanDecision_DeviceList, Naturals

\* The membership lock protects pairing and cleanup decisions, but finalized
\* enrollment can finalize after its worker releases the lock. Vera's roster
\* may still show the pre-enrollment snapshot. Its sequence must travel with
\* that observation, since enrollment already consumed it in live state.
CONSTANTS RecordFirst, PreserveCertified, MembershipLock, SequenceFence, KeepFailedRollback, ResolvePendingAdd, KeepAmbiguousGrant,
          ObservePriorGrant, ConfirmGrants, PairedSnapshot
VARIABLES pending, listed, admitted, received, certified, stopped, reconciled,
          enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grant, independent, kept
vars == <<pending, listed, admitted, received, certified, stopped, reconciled,
          enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grant, independent, kept>>

Init ==
  /\ pending = FALSE /\ listed = FALSE /\ admitted = FALSE
  /\ received = FALSE /\ certified = FALSE /\ stopped = FALSE
  /\ reconciled = FALSE
  /\ enrolling = FALSE /\ reconciling = FALSE /\ inFlight = FALSE
  /\ sequence = 0 /\ removeSequence = 0 /\ mayRemove = FALSE /\ addInFlight = FALSE /\ grant = "absent"
  /\ independent = FALSE /\ kept = TRUE

Record ==
  /\ ~stopped /\ ~pending
  /\ pending' = TRUE
  /\ UNCHANGED <<listed, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grant, independent, kept>>

SubmitAdd ==
  /\ ~stopped /\ ~admitted /\ ~addInFlight /\ (pending \/ ~RecordFirst)
  /\ listed' = TRUE /\ addInFlight' = TRUE
  /\ UNCHANGED <<pending, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, grant, independent, kept>>

FinalizeAdd ==
  /\ addInFlight
  /\ admitted' = TRUE /\ addInFlight' = FALSE
  /\ UNCHANGED <<pending, listed, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, grant, independent, kept>>

RefuseAdd ==
  /\ addInFlight
  /\ addInFlight' = FALSE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, grant, independent, kept>>

\* Seal failure could not remove the finalized key. Its local entry must stay.
FailedRollback ==
  /\ admitted /\ ~received /\ ~stopped
  /\ listed' = IF KeepFailedRollback THEN listed ELSE FALSE
  /\ stopped' = TRUE
  /\ UNCHANGED <<pending, admitted, received, certified, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grant, independent, kept>>

\* An account may admit the candidate itself. After the pairing's own grant
\* settled this would rewrite the same tuple, which no provider answer can
\* tell apart, so only grants with their own tuple are followed.
IndependentGrant ==
  /\ ~independent /\ (grant = "absent" \/ (grant = "attempted" /\ stopped))
  /\ independent' = TRUE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grant, kept>>

AttemptGrant ==
  /\ admitted /\ listed /\ pending /\ ~stopped /\ grant = "absent"
  /\ grant' = IF independent /\ ObservePriorGrant THEN "held" ELSE "attempted"
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, independent, kept>>

ConfirmGrant ==
  /\ grant = "attempted" /\ ~stopped /\ ConfirmGrants
  /\ grant' = "granted"
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, independent, kept>>

Receive ==
  /\ admitted /\ listed /\ (grant \in {"held", "granted"} \/ ~ConfirmGrants) /\ grant # "absent"
  /\ ~received /\ ~stopped
  /\ received' = TRUE
  /\ UNCHANGED <<pending, listed, admitted, certified, stopped, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grant, independent, kept>>

BeginEnroll ==
  /\ received /\ listed /\ admitted /\ ~certified /\ ~enrolling /\ ~inFlight
  /\ (~reconciling \/ ~MembershipLock)
  /\ enrolling' = TRUE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grant, independent, kept>>

SubmitEnroll ==
  /\ enrolling /\ ~inFlight /\ ~certified
  /\ inFlight' = TRUE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 enrolling, reconciling, sequence, removeSequence, mayRemove, addInFlight, grant, independent, kept>>

EndEnroll ==
  /\ enrolling
  /\ enrolling' = FALSE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grant, independent, kept>>

Certify ==
  /\ inFlight /\ admitted /\ ~certified
  /\ certified' = TRUE /\ sequence' = sequence + 1 /\ inFlight' = FALSE
  /\ UNCHANGED <<pending, listed, admitted, received, stopped, reconciled,
                 enrolling, reconciling, removeSequence, mayRemove, addInFlight, grant, independent, kept>>

Interrupt ==
  /\ ~stopped
  /\ stopped' = TRUE
  /\ UNCHANGED <<pending, listed, admitted, received, certified, reconciled,
                 enrolling, reconciling, inFlight, sequence, removeSequence, mayRemove, addInFlight, grant, independent, kept>>

\* This model has one enrollment. Until the roster catches up, its previous
\* snapshot remains readable even after the live sequence has advanced.
Snapshots == {[voter |-> FALSE, next |-> 0], [voter |-> certified, next |-> sequence]}

BeginReconcile ==
  /\ stopped /\ ~reconciled /\ ~reconciling
  /\ (~addInFlight \/ ~ResolvePendingAdd)
  /\ (~enrolling \/ ~MembershipLock)
  /\ reconciling' = TRUE
  /\ \E roster \in Snapshots :
       /\ removeSequence' = IF PairedSnapshot THEN roster.next ELSE sequence
       /\ mayRemove' = (pending /\ (withdrawInterruptedPairing(roster.voter) \/ ~PreserveCertified))
  /\ UNCHANGED <<pending, listed, admitted, received, certified, stopped, reconciled,
                 enrolling, inFlight, sequence, addInFlight, grant, independent, kept>>

Reconcile ==
  /\ reconciling
  /\ LET removed == mayRemove /\ (removeSequence = sequence \/ ~SequenceFence)
         settled == settleInterruptedGrant(grant)
         cleanup == IF settled = "retain" /\ ~KeepAmbiguousGrant THEN "revoke" ELSE settled
         canFinish == cleanup # "retain"
     IN /\ admitted' = IF removed THEN FALSE ELSE admitted
        /\ listed' = IF removed /\ canFinish THEN FALSE ELSE listed
        /\ pending' = IF mayRemove /\ (~removed \/ ~canFinish) THEN pending ELSE FALSE
        /\ reconciled' = (~mayRemove \/ (removed /\ canFinish))
        /\ kept' = (kept /\ ~(removed /\ cleanup = "revoke" /\ independent))
  /\ reconciling' = FALSE
  /\ UNCHANGED <<received, certified, stopped, enrolling, inFlight,
                 sequence, removeSequence, mayRemove, addInFlight, grant, independent>>

Next == Record \/ SubmitAdd \/ FinalizeAdd \/ RefuseAdd \/ FailedRollback \/ IndependentGrant
        \/ AttemptGrant \/ ConfirmGrant \/ Receive \/ BeginEnroll \/ SubmitEnroll
        \/ EndEnroll \/ Certify \/ Interrupt \/ BeginReconcile \/ Reconcile
Spec == Init /\ [][Next]_vars

Recoverable == reconciled => admitted = certified
CertifiedRetained == certified => admitted
ExclusiveChanges == ~(enrolling /\ reconciling)
RollbackRetainsKey == admitted => listed
GrantIntentRetained == (stopped /\ grant = "attempted" /\ ~certified) => pending
IndependentGrantRetained == kept
\* A finished removal blocks the next pairing only on a grant whose write
\* never returned; a pairing interrupted after its grant can be retried.
ReceivedPairingRetries == (stopped /\ received /\ mayRemove /\ ~reconciling /\ ~admitted) => ~pending
====
