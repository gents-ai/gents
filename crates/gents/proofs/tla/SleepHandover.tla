---- MODULE SleepHandover ----
\* lean: DeviceSwitch.afterDelivery, DeviceSwitch.requestFollowRoute
\* crates: gents-shared-home
EXTENDS LeanDecision_DeviceSwitch

\* A sleep deadline or shutdown releases the delay lock. The transition
\* already in progress still owns its announced proposal pause, and must
\* settle it by resuming on an approval error or following issued evidence.
\* The delivery response decides whether to follow. Fetching the RPC route
\* can fail independently and cannot turn a follow into a cancellation.
CONSTANTS ContinueOnRelease, FollowWithoutRoute, ResumeOnApprovalError
VARIABLES pc, locked, paused
vars == <<pc, locked, paused>>

Init == /\ pc = "begin" /\ locked = TRUE /\ paused = FALSE

Announce == /\ pc = "begin" /\ locked
            /\ pc' = "approval" /\ paused' = TRUE /\ UNCHANGED locked

Release == /\ locked
           /\ locked' = FALSE
           /\ pc' = IF pc = "begin" THEN "done"
                      ELSE IF ContinueOnRelease THEN pc ELSE "abandoned"
           /\ UNCHANGED paused

Approval == /\ pc = "approval"
            /\ pc' = "delivery" /\ UNCHANGED <<locked, paused>>

ApprovalError == /\ pc = "approval"
                 /\ pc' = "done"
                 /\ paused' = ~ResumeOnApprovalError
                 /\ UNCHANGED locked

Delivery == \E answer \in {"took_over", "refused", "unanswered"}:
            /\ pc = "delivery"
            /\ IF afterDelivery(answer) = "resume"
                 THEN /\ pc' = "done" /\ paused' = FALSE
                 ELSE /\ pc' = IF requestFollowRoute(answer) THEN "route" ELSE "follow"
                      /\ UNCHANGED paused
            /\ UNCHANGED locked

Route == /\ pc = "route" /\ pc' = "follow" /\ UNCHANGED <<locked, paused>>
RouteError == /\ pc = "route"
              /\ pc' = IF FollowWithoutRoute THEN "follow" ELSE "abandoned"
              /\ UNCHANGED <<locked, paused>>
Follow == /\ pc = "follow" /\ pc' = "done" /\ paused' = FALSE /\ UNCHANGED locked

Next == Announce \/ Release \/ Approval \/ ApprovalError \/ Delivery \/ Route \/ RouteError \/ Follow
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
Settled == (pc \in {"done", "abandoned"}) => ~paused
Concludes == <>(pc = "done" /\ ~locked /\ ~paused)
====
