---- MODULE MobileForegroundDrain ----
\* lean: none
\* crates: none
\* models: ClientSessionLoad.foreground_refresh, ClientSessionLoad.withdrawal_fences_reads, ClientSessionLoad.moved_pass_ready
\* paths: apps/gents-desktop/src/hooks/clientObservation.ts, apps/gents-desktop/src/hooks/projectionController.ts
(***************************************************************************
A burst of phone focus/show events. Until Take, any other work can join
(including a deferred delta's debt), and the visible, loaded, untracked
selection can change. The session starts first. Only a pure warm pass
starts the shared list before yielding to the session. Either read can
settle first, including by failure. A move may release the session wait
without cancelling the transport (MobileSelectionDrain). SessionReadWithdrawal
checks what can publish after a withdrawal in either order.
***************************************************************************)
EXTENDS Naturals
CONSTANTS Recheck, KeepMixed, Overlap, SpendOnce, JoinList
VARIABLES warm, mixed, session, starts, listed, settled
vars == <<warm, mixed, session, starts, listed, settled>>

Init == /\ warm = TRUE /\ mixed = FALSE /\ session = "burst"
        /\ starts = 0 /\ listed = FALSE /\ settled = FALSE
Cool == /\ session = "burst" /\ warm /\ warm' = FALSE
        /\ UNCHANGED <<mixed, session, starts, listed, settled>>
Join == /\ session = "burst" /\ ~mixed /\ mixed' = TRUE
        /\ UNCHANGED <<warm, session, starts, listed, settled>>
Take == /\ session = "burst" /\ session' = "waiting"
        /\ starts' = IF Overlap /\ (warm \/ ~Recheck) /\ (~mixed \/ ~KeepMixed)
                     THEN 1 ELSE 0
        /\ UNCHANGED <<warm, mixed, listed, settled>>
SessionDone ==
  /\ session = "waiting" /\ session' = "done"
  /\ starts' = IF starts = 0 \/ ~SpendOnce THEN starts + 1 ELSE starts
  /\ UNCHANGED <<warm, mixed, listed, settled>>
ListDone ==
  /\ starts > 0 /\ ~listed /\ listed' = TRUE
  /\ UNCHANGED <<warm, mixed, session, starts, settled>>
Settle ==
  /\ session = "done" /\ (listed \/ ~JoinList) /\ ~settled /\ settled' = TRUE
  /\ UNCHANGED <<warm, mixed, session, starts, listed>>
Next == Cool \/ Join \/ Take \/ SessionDone \/ ListDone \/ Settle
Spec == Init /\ [][Next]_vars
WarmOnly == session = "waiting" /\ starts > 0 => warm
PureOnly == session = "waiting" /\ starts > 0 => ~mixed
Prompt == session = "waiting" /\ warm /\ ~mixed => starts > 0
Once == session = "done" => starts = 1
Joined == settled => listed /\ session = "done"
====
