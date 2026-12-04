---- MODULE DeviceRemovalApproval ----
\* lean: none
\* crates: gents-store, gents-host, gents-cli
\* One account prepares removal of one device. The Node DID can later name
\* a different transport key. An interruption after removal in Vera can
\* leave the original device's transport grants present.

CONSTANTS MatchKey, KeepUntilRevoked
VARIABLES key, approvedKey, vera, grants, roster
vars == <<key, approvedKey, vera, grants, roster>>

Init ==
    /\ key = "original"
    /\ approvedKey = "none"
    /\ vera = TRUE
    /\ grants = TRUE
    /\ roster = TRUE

Authorize ==
    /\ roster /\ approvedKey = "none"
    /\ approvedKey' = key
    /\ UNCHANGED <<key, vera, grants, roster>>

Replace ==
    /\ key = "original"
    /\ key' = "replacement"
    /\ vera' = TRUE /\ grants' = TRUE /\ roster' = TRUE
    /\ UNCHANGED approvedKey

MayApply ==
    /\ approvedKey # "none"
    /\ (MatchKey => approvedKey = key)

RemoveFromVera ==
    /\ roster /\ vera /\ MayApply
    /\ vera' = FALSE
    /\ UNCHANGED <<key, approvedKey, grants, roster>>

WithdrawGrants ==
    /\ roster /\ ~vera /\ grants /\ MayApply
    /\ grants' = FALSE
    /\ UNCHANGED <<key, approvedKey, vera, roster>>

Forget ==
    /\ roster /\ ~vera /\ (~grants \/ ~KeepUntilRevoked) /\ MayApply
    /\ roster' = FALSE
    /\ UNCHANGED <<key, approvedKey, vera, grants>>

Next == Authorize \/ Replace \/ RemoveFromVera \/ WithdrawGrants \/ Forget
Spec == Init /\ [][Next]_vars

ApprovalDoesNotRemoveReplacement ==
    (key = "replacement" /\ approvedKey # key) => (vera /\ grants /\ roster)
PendingGrantsKeepRoster == (~vera /\ grants) => roster
====
