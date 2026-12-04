---- MODULE PairingStream ----
\* lean: none
\* crates: gents-p2p, gents-host
\* A submitted request persists on the active node. A response lost in
\* transit or a restarted candidate can cause the exact message to recur.
\* The signed invitation bounds new records. A stored decision can be read
\* after expiry, until it is withdrawn.
EXTENDS Naturals

CONSTANTS Deduplicate, RequireFresh, RefuseWithdrawn
VARIABLES expired, records, decision, answer
vars == <<expired, records, decision, answer>>

Init ==
    /\ expired = FALSE
    /\ records = 0
    /\ decision = "pending"
    /\ answer = "none"

Store ==
    /\ (~expired \/ ~RequireFresh)
    /\ IF Deduplicate THEN records = 0 ELSE records < 2
    /\ records' = records + 1
    /\ UNCHANGED <<expired, decision, answer>>

Expire ==
    /\ ~expired
    /\ expired' = TRUE
    /\ UNCHANGED <<records, decision, answer>>

Approve ==
    /\ records = 1 /\ ~expired /\ decision = "pending"
    /\ decision' = "approved"
    /\ UNCHANGED <<expired, records, answer>>

Withdraw ==
    /\ decision = "approved"
    /\ decision' = "withdrawn"
    /\ answer' = "none"
    /\ UNCHANGED <<expired, records>>

Read ==
    /\ records = 1
    /\ (decision = "approved" \/ (decision = "withdrawn" /\ ~RefuseWithdrawn))
    /\ answer' = "approved"
    /\ UNCHANGED <<expired, records, decision>>

Next == Store \/ Expire \/ Approve \/ Withdraw \/ Read
Spec == Init /\ [][Next]_vars

ExactRetryStoresOnce == records <= 1
NoNewRecordAfterExpiry == expired => ~ENABLED Store
ActiveDecisionRecoverableAfterExpiry ==
    (expired /\ decision = "approved") => ENABLED Read
WithdrawalPreventsReadingApproval == (decision = "withdrawn") => answer = "none"
====
