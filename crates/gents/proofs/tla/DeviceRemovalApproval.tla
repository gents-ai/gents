---- MODULE DeviceRemovalApproval ----
\* lean: none
\* crates: gents-store, gents-host, gents-cli
\* One account prepares removal of one device. The Node DID can later name
\* a different transport key. An interruption after removal in Vera can
\* leave the original device's transport grants present.

CONSTANTS MatchKey, KeepUntilRevoked, KeepUntilUnenrolled
VARIABLES key, approvedKey, vera, grants, enrollment, roster
vars == <<key, approvedKey, vera, grants, enrollment, roster>>

Init ==
    /\ key = "original"
    /\ approvedKey = "none"
    /\ vera = TRUE
    /\ grants = TRUE
    /\ enrollment = TRUE
    /\ roster = TRUE

Authorize ==
    /\ roster /\ approvedKey = "none"
    /\ approvedKey' = key
    /\ UNCHANGED <<key, vera, grants, enrollment, roster>>

Replace ==
    /\ key = "original"
    /\ key' = "replacement"
    /\ vera' = TRUE /\ grants' = TRUE /\ enrollment' = TRUE /\ roster' = TRUE
    /\ UNCHANGED approvedKey

MayApply ==
    /\ approvedKey # "none"
    /\ (MatchKey => approvedKey = key)

RemoveFromVera ==
    /\ roster /\ vera /\ MayApply
    /\ vera' = FALSE
    /\ UNCHANGED <<key, approvedKey, grants, enrollment, roster>>

WithdrawGrants ==
    /\ roster /\ ~vera /\ grants /\ MayApply
    /\ grants' = FALSE
    /\ UNCHANGED <<key, approvedKey, vera, enrollment, roster>>

RetireEnrollment ==
    /\ roster /\ ~vera /\ enrollment /\ MayApply
    /\ enrollment' = FALSE
    /\ UNCHANGED <<key, approvedKey, vera, grants, roster>>

Forget ==
    /\ roster /\ ~vera /\ (~grants \/ ~KeepUntilRevoked) /\ MayApply
    /\ (~enrollment \/ ~KeepUntilUnenrolled)
    /\ roster' = FALSE
    /\ UNCHANGED <<key, approvedKey, vera, grants, enrollment>>

Next == Authorize \/ Replace \/ RemoveFromVera \/ WithdrawGrants \/ RetireEnrollment \/ Forget
Spec == Init /\ [][Next]_vars

ApprovalDoesNotRemoveReplacement ==
    (key = "replacement" /\ approvedKey # key) => (vera /\ grants /\ roster)
PendingGrantsKeepRoster == (~vera /\ grants) => roster
PendingEnrollmentKeepsRoster == (~vera /\ enrollment) => roster
====
