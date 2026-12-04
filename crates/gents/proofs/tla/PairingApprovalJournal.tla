---- MODULE PairingApprovalJournal ----
\* lean: none
\* crates: gents-store, gents-p2p
\* A process can stop between staging the candidate's sealed answer, updating
\* its local roster, applying admission in Vera and publishing the decision.

CONSTANTS StageFirst, KeepUntilPublished
VARIABLES resident, staged, listed, applied, published
vars == <<resident, staged, listed, applied, published>>

Init ==
    /\ resident = TRUE
    /\ staged = FALSE
    /\ listed = FALSE
    /\ applied = FALSE
    /\ published = FALSE

Stage ==
    /\ resident /\ ~staged /\ ~published
    /\ staged' = TRUE
    /\ UNCHANGED <<resident, listed, applied, published>>

List ==
    /\ resident /\ ~listed /\ (staged \/ ~StageFirst)
    /\ listed' = TRUE
    /\ UNCHANGED <<resident, staged, applied, published>>

Apply ==
    /\ resident /\ listed /\ ~applied
    /\ applied' = TRUE
    /\ UNCHANGED <<resident, staged, listed, published>>

Publish ==
    /\ resident /\ staged /\ applied /\ ~published
    /\ published' = TRUE
    /\ UNCHANGED <<resident, staged, listed, applied>>

Clear ==
    /\ resident /\ staged /\ (published \/ (~KeepUntilPublished /\ applied))
    /\ staged' = FALSE
    /\ UNCHANGED <<resident, listed, applied, published>>

Crash ==
    /\ resident
    /\ resident' = FALSE
    /\ UNCHANGED <<staged, listed, applied, published>>

Recover ==
    /\ ~resident /\ staged /\ ~published
    /\ resident' = TRUE
    /\ UNCHANGED <<staged, listed, applied, published>>

Next == Stage \/ List \/ Apply \/ Publish \/ Clear \/ Crash \/ Recover
Spec == Init /\ [][Next]_vars

UnpublishedRosterIsRecoverable == (listed /\ ~published) => staged
PublishedAdmissionIsApplied == published => applied
====
