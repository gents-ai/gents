---- MODULE ShellReplyObservation ----
\* lean: none
\* crates: gents-cli
\* The opening work read can land before the shell handles the queued reply intent.
\* A store observer subscribes before its snapshot and re-reads after a change.
\* Only the commit and observation order matter here. The reply is already authorized.
EXTENDS TLC
CONSTANT BackgroundObserver
VARIABLES opening, committed, observer, changed
vars == <<opening, committed, observer, changed>>

Init == /\ opening = "reading" /\ committed = FALSE /\ observer = "start" /\ changed = FALSE
LandOpening == /\ opening = "reading" /\ opening' = "told"
               /\ UNCHANGED <<committed, observer, changed>>
CommitReply == /\ ~committed /\ committed' = TRUE
               /\ changed' = (observer \in {"reading", "waiting"})
               /\ UNCHANGED <<opening, observer>>
Subscribe == /\ ~BackgroundObserver /\ observer = "start" /\ observer' = "reading"
             /\ UNCHANGED <<opening, committed, changed>>
Read == /\ observer = "reading" /\ observer' = IF committed THEN "done" ELSE "waiting"
        /\ UNCHANGED <<opening, committed, changed>>
Receive == /\ observer = "waiting" /\ changed /\ observer' = "reading" /\ changed' = FALSE
           /\ UNCHANGED <<opening, committed>>
TakeBackground == /\ BackgroundObserver /\ opening = "told" /\ observer = "start"
                  /\ observer' = "done" /\ UNCHANGED <<opening, committed, changed>>

Next == LandOpening \/ CommitReply \/ Subscribe \/ Read \/ Receive \/ TakeBackground
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
SawStoredReply == observer = "done" => committed
ObservationCompletes == <>(observer = "done")
====
