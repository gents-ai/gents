---- MODULE DesktopComposerPress ----
\* lean: ClientShell.InterruptControl.composerAction, ClientShell.InterruptControl.acceptsPress
\* crates: gents-observe
\* paths: apps/gents-desktop/src/hooks/turnControl.ts, apps/gents-desktop/src/ui/screens/session/OpenSessionComposer.tsx, apps/gents-desktop/src/ui/screens/session/useComposerPress.ts
\* traces: violates
\* A press begins on A. Before the browser activates the same button,
\* A can hand off to B or the draft can clear, exposing Stop.
EXTENDS LeanDecision_ClientShell_InterruptControl
CONSTANT Fault
VARIABLES owner, draft, pressed, result
vars == <<owner, draft, pressed, result>>
Action == composerAction("available", TRUE, draft, TRUE)
Init == /\ owner = "A" /\ draft \in BOOLEAN
        /\ pressed = "none" /\ result = "pending"
Press == /\ pressed = "none" /\ pressed' = Action
         /\ UNCHANGED <<owner, draft, result>>
Held == pressed # "none" /\ result = "pending"
Handoff == /\ Held /\ owner = "A" /\ owner' = "B"
           /\ UNCHANGED <<draft, pressed, result>>
Clear == /\ Held /\ draft /\ draft' = FALSE /\ UNCHANGED <<owner, pressed, result>>
Activate(repeated) ==
    /\ LET accepted == acceptsPress(IF Fault = "Action" THEN Action ELSE pressed, Action,
                                   owner = "A" \/ Fault = "Owner", repeated /\ Fault # "Repeat")
       IN result' = IF accepted THEN IF owner # "A" \/ pressed # Action \/ repeated THEN "wrong" ELSE "ok"
                    ELSE IF repeated THEN "repeatIgnored" ELSE "ignored"
    /\ UNCHANGED <<owner, draft, pressed>>
Release == Held /\ Activate(FALSE)
Repeat == Held /\ Activate(TRUE)
Next == Press \/ Handoff \/ Clear \/ Release \/ Repeat
Spec == Init /\ [][Next]_vars
OnePressOneAction == result # "wrong" /\ (result = "ignored" => owner # "A" \/ pressed # Action)
====
