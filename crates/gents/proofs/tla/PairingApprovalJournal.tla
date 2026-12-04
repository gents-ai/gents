---- MODULE PairingApprovalJournal ----
\* lean: none
\* crates: gents-store, gents-p2p
\* A process can stop between staging the candidate's sealed answer, updating
\* its local roster, applying admission in Vera and publishing the decision.

CONSTANTS StageFirst, KeepUntilPublished, DenyBeforeJournal
VARIABLES resident, staged, listed, applied, published, denied
vars == <<resident, staged, listed, applied, published, denied>>

Init ==
    /\ resident = TRUE
    /\ staged = FALSE
    /\ listed = FALSE
    /\ applied = FALSE
    /\ published = FALSE
    /\ denied = FALSE

Stage ==
    /\ resident /\ ~staged /\ ~published /\ ~denied
    /\ staged' = TRUE
    /\ UNCHANGED <<resident, listed, applied, published, denied>>

List ==
    /\ resident /\ ~listed /\ ~denied /\ (staged \/ ~StageFirst)
    /\ listed' = TRUE
    /\ UNCHANGED <<resident, staged, applied, published, denied>>

Apply ==
    /\ resident /\ listed /\ ~applied /\ ~denied
    /\ applied' = TRUE
    /\ UNCHANGED <<resident, staged, listed, published, denied>>

Publish ==
    /\ resident /\ staged /\ applied /\ ~published /\ ~denied
    /\ published' = TRUE
    /\ UNCHANGED <<resident, staged, listed, applied, denied>>

Deny ==
    /\ resident /\ ~published /\ ~denied /\ (~staged \/ ~DenyBeforeJournal)
    /\ denied' = TRUE
    /\ UNCHANGED <<resident, staged, listed, applied, published>>

Clear ==
    /\ resident /\ staged /\ (published \/ (~KeepUntilPublished /\ applied))
    /\ staged' = FALSE
    /\ UNCHANGED <<resident, listed, applied, published, denied>>

Crash ==
    /\ resident
    /\ resident' = FALSE
    /\ UNCHANGED <<staged, listed, applied, published, denied>>

Recover ==
    /\ ~resident /\ staged /\ ~published
    /\ resident' = TRUE
    /\ UNCHANGED <<staged, listed, applied, published, denied>>

Next == Stage \/ List \/ Apply \/ Publish \/ Deny \/ Clear \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars

UnpublishedRosterIsRecoverable == (listed /\ ~published) => staged
PublishedAdmissionIsApplied == published => applied
DeniedAdmissionWasNeverListed == denied => ~listed
====
