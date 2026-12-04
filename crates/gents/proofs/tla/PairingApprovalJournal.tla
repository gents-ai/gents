---- MODULE PairingApprovalJournal ----
\* lean: none
\* crates: gents-store, gents-p2p
\* A process can stop between staging the candidate's sealed answer, updating
\* its local roster, applying admission in Vera and publishing the decision.

CONSTANTS StageFirst, KeepUntilPublished, DenyBeforeJournal,
          RequireFreshInvitation, ResumeStagedAfterExpiry
VARIABLES resident, staged, listed, applied, published, denied, expired
vars == <<resident, staged, listed, applied, published, denied, expired>>

Init ==
    /\ resident = TRUE
    /\ staged = FALSE
    /\ listed = FALSE
    /\ applied = FALSE
    /\ published = FALSE
    /\ denied = FALSE
    /\ expired = FALSE

Stage ==
    /\ resident /\ ~staged /\ ~published /\ ~denied
    /\ (~expired \/ ~RequireFreshInvitation)
    /\ staged' = TRUE
    /\ UNCHANGED <<resident, listed, applied, published, denied, expired>>

List ==
    /\ resident /\ ~listed /\ ~denied /\ (staged \/ ~StageFirst)
    /\ listed' = TRUE
    /\ UNCHANGED <<resident, staged, applied, published, denied, expired>>

Apply ==
    /\ resident /\ listed /\ ~applied /\ ~denied
    /\ applied' = TRUE
    /\ UNCHANGED <<resident, staged, listed, published, denied, expired>>

Publish ==
    /\ resident /\ staged /\ applied /\ ~published /\ ~denied
    /\ (~expired \/ ResumeStagedAfterExpiry)
    /\ published' = TRUE
    /\ UNCHANGED <<resident, staged, listed, applied, denied, expired>>

Deny ==
    /\ resident /\ ~published /\ ~denied /\ (~staged \/ ~DenyBeforeJournal)
    /\ denied' = TRUE
    /\ UNCHANGED <<resident, staged, listed, applied, published, expired>>

Clear ==
    /\ resident /\ staged /\ (published \/ (~KeepUntilPublished /\ applied))
    /\ staged' = FALSE
    /\ UNCHANGED <<resident, listed, applied, published, denied, expired>>

Crash ==
    /\ resident
    /\ resident' = FALSE
    /\ UNCHANGED <<staged, listed, applied, published, denied, expired>>

Recover ==
    /\ ~resident /\ staged /\ ~published
    /\ resident' = TRUE
    /\ UNCHANGED <<staged, listed, applied, published, denied, expired>>

Expire ==
    /\ ~expired
    /\ expired' = TRUE
    /\ UNCHANGED <<resident, staged, listed, applied, published, denied>>

Next == Stage \/ List \/ Apply \/ Publish \/ Deny \/ Clear \/ Crash \/ Recover \/ Expire
Spec == Init /\ [][Next]_vars

UnpublishedRosterIsRecoverable == (listed /\ ~published) => staged
PublishedAdmissionIsApplied == published => applied
DeniedAdmissionWasNeverListed == denied => ~listed
NoNewApprovalAfterExpiry == expired => ~ENABLED Stage
ExpiredApprovalCanPublish ==
    (resident /\ staged /\ applied /\ expired /\ ~published /\ ~denied) => ENABLED Publish
====
