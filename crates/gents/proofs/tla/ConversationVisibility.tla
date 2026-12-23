---- MODULE ConversationVisibility ----
\* lean: ClientShell.InterruptControl.steerAction, ClientShell.InterruptControl.staleTip, ClientShell.InterruptControl.refreshSoon
\* crates: none
\* paths: apps/gents-desktop/src/hooks/sessionReads.ts, apps/gents-desktop/src/ui/screens/PendingTray.tsx
\* traces: violates
\* A single owner, follow-up and tool. An old tip may cross a live update,
\* the queue read or the owner's handoff. Delivery uses the physical fence.
EXTENDS LeanDecision_ClientShell_InterruptControl
CONSTANT Fault
VARIABLES live, sent, listed, compatible, clicked, delivery, tool, shown, urgent
vars == <<live, sent, listed, compatible, clicked, delivery, tool, shown, urgent>>
Init ==
    /\ live = TRUE /\ sent = FALSE /\ listed = FALSE /\ compatible \in BOOLEAN
    /\ clicked = FALSE /\ delivery = "none"
    /\ tool = FALSE /\ shown = FALSE /\ urgent = FALSE
Send ==
    /\ live /\ ~sent /\ sent' = TRUE
    /\ UNCHANGED <<live, listed, compatible, clicked, delivery, tool, shown, urgent>>
QueueRead ==
    /\ sent /\ ~listed /\ listed' = TRUE
    /\ UNCHANGED <<live, sent, compatible, clicked, delivery, tool, shown, urgent>>
Click ==
    /\ sent /\ live /\ ~clicked
    /\ steerAction(live, TRUE, listed, compatible) # "hidden"
    /\ clicked' = TRUE
    /\ delivery' = IF Fault = "Unfenced" /\ ~listed THEN "bad" ELSE delivery
    /\ UNCHANGED <<live, sent, listed, compatible, tool, shown, urgent>>
Deliver ==
    /\ clicked /\ delivery = "none" /\ listed
    /\ (steerAction(live, TRUE, listed, compatible) = "deliver"
        \/ (Fault = "Handoff" /\ compatible))
    /\ delivery' = IF live /\ compatible THEN "ok" ELSE "bad"
    /\ UNCHANGED <<live, sent, listed, compatible, clicked, tool, shown, urgent>>
Handoff ==
    /\ live /\ live' = FALSE
    /\ UNCHANGED <<sent, listed, compatible, clicked, delivery, tool, shown, urgent>>
ToolUpdate ==
    /\ live /\ ~tool /\ tool' = TRUE
    /\ urgent' = (Fault # "Late" /\ refreshSoon(FALSE, TRUE, FALSE))
    /\ UNCHANGED <<live, sent, listed, compatible, clicked, delivery, shown>>
Tip ==
    /\ tool /\ ~shown /\ shown' = TRUE /\ urgent' = FALSE
    /\ UNCHANGED <<live, sent, listed, compatible, clicked, delivery, tool>>
DelayedTip ==
    /\ shown
    /\ shown' = (Fault # "Blink" /\ staleTip(TRUE, TRUE, FALSE))
    /\ UNCHANGED <<live, sent, listed, compatible, clicked, delivery, tool, urgent>>
Next == Send \/ QueueRead \/ Click \/ Deliver \/ Handoff \/ ToolUpdate \/ Tip \/ DelayedTip
Spec == Init /\ [][Next]_vars
Fenced == delivery # "bad"
Visible == tool => shown \/ urgent
====
