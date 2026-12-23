---- MODULE SleepHandover ----
\* lean: DeviceSwitch.afterDelivery, DeviceSwitch.requestFollowRoute
\* crates: gents-shared-home, gents-host
EXTENDS LeanDecision_DeviceSwitch

\* A sleep deadline or shutdown releases the delay lock. The transition
\* already in progress still owns its announced proposal pause, and must
\* settle it by resuming on an approval error or following issued evidence.
\* The delivery response decides whether to follow. Fetching the RPC route
\* can fail independently and cannot turn a follow into a cancellation.
\* An approved certificate is journaled before delivery, and the switch
\* watcher redelivers a journaled certificate on every probe, so a refused
\* handover may resume proposals only after its journal entry is gone.
\* A journal write that reports an error may still have replaced the record,
\* so it is settled like a refusal. Vera stores the announcement before it
\* returns the change, so a restart keeps the pause (`HostedNode::hand_over`).
CONSTANTS ContinueOnRelease, FollowWithoutRoute, ResumeOnApprovalError,
          ResumeBeforeAbandon, ResumeOnJournalError
VARIABLES pc, locked, paused, journaled, successor
vars == <<pc, locked, paused, journaled, successor>>

Init == /\ pc = "begin" /\ locked = TRUE /\ paused = FALSE
        /\ journaled = FALSE /\ successor = FALSE

Announce == /\ pc = "begin" /\ locked
            /\ pc' = "approval" /\ paused' = TRUE /\ UNCHANGED <<locked, journaled, successor>>

Release == /\ locked
           /\ locked' = FALSE
           /\ pc' = IF pc = "begin" THEN "done"
                      ELSE IF ContinueOnRelease THEN pc ELSE "abandoned"
           /\ UNCHANGED <<paused, journaled, successor>>

Approval == /\ pc = "approval"
            /\ pc' = "delivery" /\ journaled' = TRUE
            /\ UNCHANGED <<locked, paused, successor>>

JournalError == \E landed \in BOOLEAN:
                /\ pc = "approval"
                /\ journaled' = landed
                /\ IF ResumeOnJournalError
                     THEN pc' = "done" /\ paused' = FALSE
                     ELSE pc' = "cleanup" /\ UNCHANGED paused
                /\ UNCHANGED <<locked, successor>>

ApprovalError == /\ pc = "approval"
                 /\ pc' = "done"
                 /\ paused' = ~ResumeOnApprovalError
                 /\ UNCHANGED <<locked, journaled, successor>>

Delivery == \E answer \in {"took_over", "refused", "unanswered"}:
            /\ pc = "delivery"
            /\ IF afterDelivery(answer) = "resume"
                 THEN /\ pc' = "cleanup" /\ UNCHANGED paused
                 ELSE /\ pc' = IF requestFollowRoute(answer) THEN "route" ELSE "follow"
                      /\ UNCHANGED paused
            /\ UNCHANGED <<locked, journaled, successor>>

\* role::abandon removes the journaled certificate, or fails and leaves it.
AbandonDone == /\ pc = "cleanup"
               /\ pc' = "done" /\ paused' = FALSE /\ journaled' = FALSE
               /\ UNCHANGED <<locked, successor>>
AbandonFailed == /\ pc = "cleanup"
                 /\ pc' = "held"
                 /\ paused' = IF ResumeBeforeAbandon THEN FALSE ELSE paused
                 /\ UNCHANGED <<locked, journaled, successor>>

\* The watcher redelivers the journal once the successor stops refusing.
Redeliver == /\ journaled /\ pc \in {"held", "done"} /\ ~successor
             /\ successor' = TRUE
             /\ UNCHANGED <<pc, locked, paused, journaled>>

Route == /\ pc = "route" /\ pc' = "follow" /\ UNCHANGED <<locked, paused, journaled, successor>>
RouteError == /\ pc = "route"
              /\ pc' = IF FollowWithoutRoute THEN "follow" ELSE "abandoned"
              /\ UNCHANGED <<locked, paused, journaled, successor>>
Follow == /\ pc = "follow" /\ pc' = "done" /\ paused' = FALSE /\ journaled' = FALSE
          /\ UNCHANGED <<locked, successor>>

\* A failed follow can leave an older record without a pending switch.
\* settle_refused must still honor the outgoing certificate on restart.
Restart(resume) == /\ pc = "held" /\ journaled
                   /\ paused' = IF resume THEN FALSE ELSE paused
                   /\ UNCHANGED <<pc, locked, journaled, successor>>
Next == Announce \/ Release \/ Approval \/ JournalError \/ ApprovalError \/ Delivery \/ Route \/ RouteError \/ Follow
        \/ AbandonDone \/ AbandonFailed \/ Redeliver \/ Restart(FALSE)
VARIABLE relayOpen
shutdownVars == <<vars, relayOpen>>
ShutdownStep(early) == (Next /\ UNCHANGED relayOpen)
                       \/ (relayOpen /\ (early \/ pc \in {"done", "held"})
                           /\ relayOpen' = FALSE /\ UNCHANGED vars)
ShutdownInit == Init /\ relayOpen = TRUE
Spec == ShutdownInit /\ [][ShutdownStep(FALSE)]_shutdownVars /\ WF_shutdownVars(ShutdownStep(FALSE))
EarlyRelayStop == ShutdownInit /\ [][ShutdownStep(TRUE)]_shutdownVars
RelayUntilHandover == ~relayOpen => pc \in {"done", "held"}
\* Removing the restart check allows the old holder to resume before redelivery.
UnsafeRestart == ShutdownInit /\ [][ShutdownStep(FALSE) \/ (Restart(TRUE) /\ UNCHANGED relayOpen)]_shutdownVars
Settled == (pc \in {"done", "abandoned"}) => ~paused
Fenced == successor => paused
Concludes == <>((pc = "done" /\ ~locked /\ ~paused) \/ pc = "held")
====
