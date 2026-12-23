---- MODULE DesktopInterrupt ----
\* lean: ClientShell.InterruptControl.showStop, ClientShell.InterruptControl.acceptsEscape, ClientShell.InterruptControl.stopPending, ClientShell.InterruptControl.showPendingInput
\* crates: none
\* models: ClientShell.InterruptControl.target, ClientShell.InterruptControl.stopping, ClientShell.SessionTurn.queuedBehind, ClientShell.SessionTurn.orderedQueued
\* paths: apps/gents-desktop/src/ui/screens/PendingTray.tsx, apps/gents-desktop/src/hooks/chatActions.ts, apps/gents-desktop/src/ui/hooks/useClient.ts, apps/gents-desktop/src/hooks/desktopApp.ts, apps/gents-desktop/src/hooks/sessionStore.ts, apps/gents-desktop/src/ui/screens/session/OpenSession.tsx, apps/gents-desktop/src/ui/screens/session/OpenSessionComposer.tsx, apps/gents-desktop/src/ui/screens/pendingInputs.ts, apps/gents-desktop/src/ui/screens/activity-status.ts
\* traces: violates
\* Two successive request identities A and B in one selected session. U
\* appends behind A. The send reply and snapshot are independent deliveries.
\* Stop dispatch and local feedback share a step. Its receipt is not a
\* terminal observation. A later render may already show the next owner.
\* trace actors: Accept, Reject => replies{member}
EXTENDS Naturals, LeanDecision_ClientShell_InterruptControl

CONSTANT Fault
VARIABLES turn, draft, input, ack, localRow, held, requested, replies, owed, repeatedStop
vars == <<turn, draft, input, ack, localRow, held, requested, replies, owed, repeatedStop>>

Active == turn \in {"A", "B"}
Stopping == stopPending(Active, Active, requested = turn, FALSE)
Sending == input # "absent" /\ ~ack
Button == showStop(Active /\ ~Sending, Sending /\ Fault # "Submit", Active)
          /\ ~(Fault = "Draft" /\ draft)
Linked == input = "queued" /\ turn = "A"
Supplement == Fault # "Queue" /\
    showPendingInput(input \in {"queued", "folded"}, Linked, input = "folded", FALSE)
Tray == Linked \/ Supplement \/ localRow

Init ==
    /\ turn = "A" /\ draft = FALSE /\ input = "absent" /\ ack = FALSE
    /\ localRow = FALSE /\ held = FALSE /\ requested = "none"
    /\ replies = {} /\ owed = {} /\ repeatedStop = FALSE

controls == <<held, requested, replies, owed, repeatedStop>>
message == <<draft, input, ack, localRow>>

Write ==
    /\ ~draft /\ draft' = TRUE
    /\ UNCHANGED <<turn, input, ack, localRow, controls>>

Send ==
    /\ turn = "A" /\ draft /\ input = "absent"
    /\ input' = "sent" /\ draft' = FALSE
    /\ UNCHANGED <<turn, ack, localRow, controls>>

Acknowledge ==
    /\ input # "absent" /\ ~ack /\ ack' = TRUE
    /\ localRow' = (input = "sent" \/ (Fault = "LateAck" /\ input = "folded"))
    /\ UNCHANGED <<turn, draft, input, controls>>

ObserveQueue ==
    /\ input = "sent" /\ input' = "queued" /\ localRow' = FALSE
    /\ UNCHANGED <<turn, draft, ack, controls>>

Fold ==
    /\ input = "queued" /\ input' = "folded"
    /\ UNCHANGED <<turn, draft, ack, localRow, controls>>

Stop ==
    /\ Button /\ ~Stopping
    /\ requested' = turn
    /\ replies' = replies \cup {turn}
    /\ owed' = owed \cup {turn}
    /\ UNCHANGED <<turn, message>>

Click ==
    /\ Stop
    /\ UNCHANGED <<held, repeatedStop>>

Escape ==
    /\ Stop
    /\ acceptsEscape(FALSE, FALSE, FALSE, held /\ Fault # "Repeat")
    /\ held' = TRUE
    /\ repeatedStop' = (repeatedStop \/ held)

KeyUp ==
    /\ held /\ held' = FALSE
    /\ UNCHANGED <<turn, message, requested, replies, owed, repeatedStop>>

Accept ==
    /\ \E id \in replies :
          /\ replies' = replies \ {id}
          /\ requested' = IF Fault = "Receipt" THEN "none" ELSE requested
    /\ UNCHANGED <<turn, message, held, owed, repeatedStop>>

Reject ==
    /\ \E id \in replies :
          /\ replies' = replies \ {id}
          /\ requested' = IF requested = id \/ Fault = "LateFailure" THEN "none" ELSE requested
          /\ owed' = owed \ {id}
    /\ UNCHANGED <<turn, message, held, repeatedStop>>

Handoff ==
    /\ ((turn = "A" /\ turn' \in {"idle", "B"}) \/ (turn = "idle" /\ turn' = "B"))
    /\ UNCHANGED <<message, controls>>

Next == Write \/ Send \/ Acknowledge \/ ObserveQueue \/ Fold \/ Click \/ Escape
        \/ KeyUp \/ Accept \/ Reject \/ Handoff

Spec == Init /\ [][Next]_vars
StopWhileDrafting == Active /\ draft => Button
StopDuringSubmission == Active /\ Sending => Button
ImmediateFeedback == Active => (Stopping = (turn \in owed))
OnePressOneTurn == ~repeatedStop
PendingSurvivesHandoff == (input = "queued" \/ (input = "sent" /\ ack)) => Tray
NoResurrection == input = "folded" => ~Tray
====
