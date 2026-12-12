---- MODULE SessionQueueProgress ----
\* lean: Triggers.Durable.sessionFollowupAllowed, RequestContext.watcherRefuses
\* crates: gents-session, gents
\* The session head writer and a watcher scanning the next request.
\* B can arrive on either side of A's failure. An optional malformed
\* pending arrival between them must settle without starting execution.
EXTENDS SessionHeadObservation, LeanDecision_Triggers_Durable, LeanDecision_RequestContext

CONSTANTS ReleaseFailed, RejectInvalid
VARIABLES invalid, offered
queueVars == <<vars, invalid, offered>>

QueueInit == Init /\ invalid \in BOOLEAN /\ offered = FALSE
FailA ==
  /\ state["A"] = "claimed"
  /\ Settle("A", "failed")
Write == (ClaimA \/ FailA \/ AdmitB) /\ UNCHANGED <<invalid, offered>>

Refuse ==
  /\ state["B"] = "pending" /\ invalid
  /\ RejectInvalid /\ watcherRefuses("malformed")
  /\ invalid' = FALSE /\ UNCHANGED <<vars, offered>>

Offer ==
  /\ state["B"] = "pending" /\ ~offered /\ ~invalid
  /\ ReleaseFailed \/ state["A"] # "failed"
  /\ sessionFollowupAllowed(state["A"])
  /\ offered' = TRUE /\ UNCHANGED <<vars, invalid>>

Dispatch == offered /\ ClaimB /\ UNCHANGED <<invalid, offered>>
QueueNext == Write \/ Refuse \/ Offer \/ Dispatch
QueueSpec == QueueInit /\ [][QueueNext]_queueVars
             /\ WF_queueVars(Write) /\ WF_queueVars(Refuse)
             /\ WF_queueVars(Offer) /\ WF_queueVars(Dispatch)

InOrder == offered => state["A"] = "failed" /\ ~invalid
NextClaimed == <>(state["B"] = "claimed")
====
