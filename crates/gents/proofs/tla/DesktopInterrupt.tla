---- MODULE DesktopInterrupt ----
\* lean: ClientShell.InterruptControl.control, ClientShell.InterruptControl.composerAction, ClientShell.InterruptControl.acceptsEscape, ClientShell.InterruptControl.placement
\* crates: gents-observe
\* models: ClientShell.InterruptControl.route, ClientShell.InterruptControl.target, ClientShell.SessionTurn.queuedBehind, ClientShell.SessionTurn.orderedQueued, SessionQueue.ordinary_queued_input_never_folds
\* paths: apps/gents-desktop/src/hooks/turnControl.ts, apps/gents-desktop/src/ui/screens/stream-reveal.ts, apps/gents-desktop/src/hooks/chatStore.ts, apps/gents-desktop/src/ui/screens/PendingTray.tsx, apps/gents-desktop/src/hooks/chatActions.ts, apps/gents-desktop/src/ui/hooks/useClient.ts, apps/gents-desktop/src/hooks/desktopApp.ts, apps/gents-desktop/src/hooks/sessionStore.ts, apps/gents-desktop/src/ui/screens/session/OpenSession.tsx, apps/gents-desktop/src/ui/screens/session/OpenSessionComposer.tsx, apps/gents-desktop/src/ui/screens/pendingInputs.ts, apps/gents-desktop/src/ui/screens/activity-status.ts
\* traces: violates
\* A owns the session before B or the follow-up U takes over. X is
\* a second session. A reply can land before or after any observation.
\* trace actors: Accept, Reject => replies{member}
EXTENDS Naturals, LeanDecision_ClientShell_InterruptControl

CONSTANT Fault
VARIABLES turn, life, away, draft, input, delivery, ack, localRow, held,
          requested, replies, owed, observed, repeatedStop
screen == <<turn, life, away>>
message == <<draft, input, delivery, ack, localRow>>
stops == <<held, requested, replies, owed, observed, repeatedStop>>
vars == <<screen, message, stops>>

Owner == IF away THEN "X" ELSE turn
State == IF away THEN "running" ELSE life
Live == State \in {"running", "waiting_for_claim"}
Sending == input # "absent" /\ ~ack
Awaiting == input = "sent" /\ ack
Phase == CASE Sending -> "submitting" [] Awaiting -> "awaiting"
           [] Live -> "active" [] OTHER -> "idle"
Button == IF (draft /\ Fault = "Draft") \/ (Sending /\ State = "running" /\ Fault = "Submit")
              \/ (Sending /\ State = "waiting_for_claim" /\ Fault = "Waiting")
          THEN "hidden"
          ELSE control(Phase, State, Owner \in requested, Owner \in observed /\ Fault # "Observed")
Primary == composerAction(IF Fault = "SteerAfterStop" /\ Button = "stopping" THEN "available" ELSE Button,
                          State = "running", draft, TRUE)
Target == IF Fault = "Unseen" /\ Awaiting /\ ~Live THEN "U"
          ELSE IF Button = "hidden" THEN "none" ELSE Owner
Linked == input = "queued" /\ turn = "A"
Place == placement(input = "published" /\ Fault # "Duplicate", input = "folded", turn = "U",
                   Linked, input \in {"queued","published"} /\ Fault # "Queue",
                   IF localRow THEN "queued" ELSE "none")
Tray == Place = "queue" \/ (Fault = "LateAck" /\ localRow)

Init ==
    /\ turn = "A" /\ life \in {"waiting_for_claim","running"} /\ away = FALSE
    /\ draft = FALSE /\ input = "absent" /\ delivery = "none" /\ ack = FALSE /\ localRow = FALSE
    /\ held = FALSE /\ requested = {} /\ replies = {} /\ owed = {} /\ observed = {} /\ repeatedStop = FALSE

Write ==
    /\ ~away /\ Live /\ turn = "A" /\ ~draft /\ input = "absent"
    /\ draft' = TRUE /\ UNCHANGED <<screen, input, delivery, ack, localRow, stops>>

Send ==
    /\ ~away /\ Live /\ draft /\ turn = "A" /\ input = "absent"
    /\ delivery' \in {Primary, composerAction(Button, State = "running", draft, FALSE)}
    /\ input' = "sent" /\ draft' = FALSE
    /\ UNCHANGED <<screen, ack, localRow, stops>>

Acknowledge ==
    /\ input # "absent" /\ ~ack /\ ack' = TRUE
    /\ localRow' = (input = "sent" \/ (Fault = "LateAck" /\ input = "folded"))
    /\ UNCHANGED <<screen, draft, input, delivery, stops>>

ObserveQueue ==
    /\ input = "sent" /\ input' = "queued" /\ localRow' = FALSE
    /\ UNCHANGED <<screen, draft, delivery, ack, stops>>

Fold ==
    /\ input \in {"sent","queued"} /\ delivery = "steer" /\ turn = "A" /\ life = "running"
    /\ input' = "folded" /\ localRow' = FALSE
    /\ UNCHANGED <<screen, draft, delivery, ack, stops>>

Publish ==
    /\ input = "queued" /\ input' = "published"
    /\ UNCHANGED <<screen, draft, delivery, ack, localRow, stops>>

Start ==
    /\ ~away /\ life = "waiting_for_claim" /\ life' = "running"
    /\ UNCHANGED <<turn, away, message, stops>>

Retire ==
    /\ requested' = requested \ {turn} /\ owed' = owed \ {turn}
    /\ observed' = observed \ {turn}
    /\ UNCHANGED <<held, replies, repeatedStop>>

Claim ==
    /\ input \in {"sent","queued"} /\ turn # "U"
    /\ turn' = "U" /\ life' = "running" /\ input' = "claimed"
    /\ localRow' = (Fault = "Claim" /\ localRow)
    /\ Retire /\ UNCHANGED <<away, draft, delivery, ack>>

Handoff ==
    /\ ~away /\ ~draft /\ turn = "A" /\ life # "completed"
    /\ ( (turn' = "A" /\ life' = "completed") \/ (turn' = "B" /\ life' = "running") )
    /\ localRow' = (localRow /\ ~(Fault = "Forget" /\ turn' = "B"))
    /\ Retire /\ UNCHANGED <<away, draft, input, delivery, ack>>

Navigate ==
    /\ input = "absent" /\ ~draft /\ turn = "A" /\ life = "running"
    /\ away' = ~away
    /\ UNCHANGED <<turn,life,message,stops>>

Stop ==
    /\ Button = "available"
    /\ requested' = IF Fault = "Navigation" THEN {Owner} ELSE requested \cup {Owner}
    /\ replies' = replies \cup {Owner}
    /\ owed' = owed \cup {Owner}
    /\ UNCHANGED <<screen, message, observed>>

Click ==
    /\ Stop /\ UNCHANGED <<held, repeatedStop>>

Escape ==
    /\ Stop /\ acceptsEscape(FALSE, FALSE, FALSE, held /\ Fault # "Repeat")
    /\ held' = TRUE /\ repeatedStop' = (repeatedStop \/ held)

KeyUp ==
    /\ held /\ held' = FALSE
    /\ UNCHANGED <<screen, message, requested, replies, owed, observed, repeatedStop>>

ObserveStop ==
    /\ Live /\ Owner \notin observed /\ observed' = observed \cup {Owner}
    /\ UNCHANGED <<screen, message, requested, replies, owed, held, repeatedStop>>

Accept ==
    /\ \E id \in replies :
          /\ replies' = replies \ {id}
          /\ requested' = IF Fault = "Receipt" THEN {} ELSE requested
    /\ UNCHANGED <<screen, message, held, observed, owed, repeatedStop>>

Reject ==
    /\ \E id \in replies :
          /\ replies' = replies \ {id}
          /\ requested' = IF Fault = "LateFailure" THEN {} ELSE requested \ {id}
          /\ owed' = owed \ {id}
    /\ UNCHANGED <<screen, message, held, observed, repeatedStop>>

Next == Write \/ Send \/ Acknowledge \/ ObserveQueue \/ Fold \/ Publish \/ Start
        \/ Handoff \/ Claim \/ Navigate \/ Click \/ Escape \/ KeyUp \/ Accept \/ Reject \/ ObserveStop
Spec == Init /\ [][Next]_vars
NoSteerAfterStop == Button = "stopping" => Primary # "steer"
StopWhileDrafting == Live /\ draft => Button # "hidden"
StopDuringSubmission == Live /\ Sending => Button # "hidden"
OnlyDisplayedOwner == Target = (IF Live THEN Owner ELSE "none")
ImmediateFeedback == (Button = "stopping") = (Live /\ Owner \in (owed \cup observed))
OnePressOneTurn == ~repeatedStop
PendingSurvivesHandoff == (input = "queued" \/ (input = "sent" /\ ack)) => Tray
NoResurrection == input \in {"folded", "claimed", "published"} => ~Tray
ClaimRetiresCopy == turn = "U" => ~localRow
====
