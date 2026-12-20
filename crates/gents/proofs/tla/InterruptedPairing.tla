---- MODULE InterruptedPairing ----
\* lean: DeviceList.withdrawInterruptedPairing
\* crates: gents-cli, gents-shared-home, gents-client-ops
EXTENDS LeanDecision_DeviceList

\* The active device durably records its pending candidate before admitting
\* it. The membership lock serializes the worker certification and cleanup.
\* An interrupted CLI can clear its pending record only once cleanup or
\* certified enrollment has settled. The joiner may receive the decision
\* without the active device ever seeing its signed confirmation.
CONSTANTS RecordFirst, PreserveCertified
VARIABLES pending, admitted, received, certified, stopped, reconciled
vars == <<pending, admitted, received, certified, stopped, reconciled>>

Init ==
  /\ pending = FALSE
  /\ admitted = FALSE
  /\ received = FALSE
  /\ certified = FALSE
  /\ stopped = FALSE
  /\ reconciled = FALSE

Record ==
  /\ ~stopped /\ ~pending
  /\ pending' = TRUE
  /\ UNCHANGED <<admitted, received, certified, stopped, reconciled>>

Admit ==
  /\ ~stopped /\ ~admitted /\ (pending \/ ~RecordFirst)
  /\ admitted' = TRUE
  /\ UNCHANGED <<pending, received, certified, stopped, reconciled>>

Receive ==
  /\ admitted /\ ~received /\ ~stopped
  /\ received' = TRUE
  /\ UNCHANGED <<pending, admitted, certified, stopped, reconciled>>

Certify ==
  /\ received /\ admitted /\ ~certified
  /\ certified' = TRUE
  /\ UNCHANGED <<pending, admitted, received, stopped, reconciled>>

Interrupt ==
  /\ ~stopped
  /\ stopped' = TRUE
  /\ UNCHANGED <<pending, admitted, received, certified, reconciled>>

Reconcile ==
  /\ stopped /\ ~reconciled
  /\ admitted' = IF pending /\ (withdrawInterruptedPairing(certified) \/ ~PreserveCertified)
                    THEN FALSE ELSE admitted
  /\ pending' = FALSE
  /\ reconciled' = TRUE
  /\ UNCHANGED <<received, certified, stopped>>

Next == Record \/ Admit \/ Receive \/ Certify \/ Interrupt \/ Reconcile
Spec == Init /\ [][Next]_vars

Recoverable == reconciled => admitted = certified
CertifiedRetained == certified => admitted
====
