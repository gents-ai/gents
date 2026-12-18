---- MODULE WatcherReport ----
\* lean: Request.CrossActorAuthorization.WatcherReport.report, Request.CrossActorAuthorization.WatcherReport.confirmed
\* crates: gents-session, gents-store
\* Each scan joins its owned reads before reporting the transaction
\* result. WithSubscriber scopes the poll, run_owned captures its dispatcher
\* and the child can emit an unrelated diagnostic. A log observer may also
\* miss a report (the empty capture seen under contention). The scan's
\* returned reports are independent of the dispatcher and its filters.
EXTENDS Naturals, Sequences, LeanDecision_Request_CrossActorAuthorization_WatcherReport
CONSTANT Scoped, OnlyReports, Returned
VARIABLES pc, dispatcher, events
vars == <<pc, dispatcher, events>>
Scans == {"ours", "other"}
Init == /\ pc = [s \in Scans |-> 0]
        /\ dispatcher = [s \in Scans |-> "global"]
        /\ events = <<>>
Spawn(s) ==
  /\ pc[s] = 0
  /\ dispatcher' = [dispatcher EXCEPT ![s] = s]
  /\ pc' = [pc EXCEPT ![s] = 1]
  /\ UNCHANGED events
Owned(s) ==
  /\ pc[s] = 1
  /\ events' = IF ~OnlyReports /\ dispatcher[s] = "ours"
                THEN Append(events, <<s, "diagnostic">>) ELSE events
  /\ pc' = [pc EXCEPT ![s] = 2]
  /\ UNCHANGED dispatcher
Resume(s) ==
  /\ pc[s] \in {2, 3}
  /\ \E captured \in BOOLEAN :
       LET visible == pc[s] = 3
           outcome == confirmed(visible)
           observe == IF Returned THEN (~Scoped \/ s = "ours")
                      ELSE dispatcher[s] = "ours" /\ captured
       IN events' = IF observe /\ report(outcome)
                    THEN Append(events, <<s, IF visible THEN "visible" ELSE "revoked">>)
                    ELSE events
  /\ pc' = [pc EXCEPT ![s] = @ + 1]
  /\ UNCHANGED dispatcher
Next == (\E s \in Scans : Spawn(s) \/ Owned(s) \/ Resume(s))
        \/ ((\A s \in Scans : pc[s] = 4) /\ UNCHANGED vars)
OwnReports == events = IF pc["ours"] = 4 THEN <<<<"ours", "visible">>>> ELSE <<>>
Spec == Init /\ [][Next]_vars
====
