---- MODULE SessionQueueHandoff ----
\* lean: none
\* crates: none
\* models: ClientSessionLoad.Step, ClientSessionLoad.withdrawal_fences_reads, ClientObservationOrdering.accepts, ClientShell.InterruptControl.steerAction
\* paths: apps/gents-desktop/src/hooks/sessionReads.ts, apps/gents-desktop/src/hooks/chatActions.ts
(***************************************************************************
A running chat A is held while an uncached listed B loads. A queued Steer
on A waits for a physical listing. A move back or a fresh read following
withdrawal can name the very same turn and queue entry. Even then the old
click cannot borrow the new listing. Observe the dispatch, not its result.
***************************************************************************)
CONSTANTS ClearHeld, RequireReply, CheckIntent
VARIABLES place, grant, held, click, stale
vars == <<place, grant, held, click, stale>>
Init == /\ place = "A" /\ grant = "initial" /\ held = "old"
        /\ click = "reading" /\ stale = FALSE
Leave == /\ place = "A" /\ place' = "B"
         /\ UNCHANGED <<grant, held, click, stale>>
Return == /\ place = "B" /\ place' = "back"
          /\ UNCHANGED <<grant, held, click, stale>>
Withdraw == /\ grant = "initial" /\ grant' = "lost"
            /\ held' = IF ClearHeld \/ place # "B" THEN "none" ELSE held
            /\ UNCHANGED <<place, click, stale>>
Fresh == /\ grant = "lost" /\ place # "B"
         /\ grant' = "restored" /\ held' = "fresh"
         /\ UNCHANGED <<place, click, stale>>
\* The old read returns no answer once superseded or withdrawn.
Reply == /\ click = "reading"
         /\ click' = IF grant = "initial" /\ place # "B" THEN "accepted" ELSE "discarded"
         /\ UNCHANGED <<place, grant, held, stale>>
Resume ==
  /\ click \in {"accepted", "discarded"} /\ click' = "done"
  /\ LET intent == place = "A"
         sameReply == click = "accepted" /\ held = "old"
         deliver == place # "B" /\ held # "none" /\ grant # "lost"
                    /\ (intent \/ ~CheckIntent) /\ (sameReply \/ ~RequireReply)
     IN stale' = (deliver /\ (~intent \/ grant # "initial"))
  /\ UNCHANGED <<place, grant, held>>
Spec == Init /\ [][Leave \/ Return \/ Withdraw \/ Fresh \/ Reply \/ Resume]_vars
NoWithdrawnCopy == grant # "initial" => held # "old"
NoStaleSteer == ~stale
====
