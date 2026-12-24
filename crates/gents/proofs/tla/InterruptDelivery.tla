---- MODULE InterruptDelivery ----
\* lean: SessionQueue.InterruptGeneration.observerStep, SessionQueue.InterruptGeneration.drainOutcome, ClientShell.InterruptControl.preserveFeedback
\* crates: gents-session, gents
\* models: SessionQueue.InterruptGeneration.runningInterrupted
\* paths: apps/gents-desktop/src/hooks/turnControl.ts, apps/gents-desktop/src/hooks/sessionStore.ts
\* traces: violates
\* One running request, a single transient failure, and a store write that
\* can finish before or after the marker passes the claim. The read deadline
\* is abstract. The paused-clock observer tests check the actual deadlines.
EXTENDS LeanDecision_SessionQueue_InterruptGeneration, LeanDecision_ClientShell_InterruptControl
CONSTANT Fault
VARIABLES committed, feed, failed, step, writing, cancelled, seen, display
vars == <<committed, feed, failed, step, writing, cancelled, seen, display>>
Init ==
    /\ committed = FALSE /\ feed \in BOOLEAN /\ failed = FALSE
    /\ step = "initial" /\ writing = TRUE /\ cancelled = FALSE
    /\ seen = "running" /\ display = "running"

Commit ==
    /\ ~committed /\ committed' = TRUE
    /\ UNCHANGED <<feed, failed, step, writing, cancelled, seen, display>>
FailRead ==
    /\ ~failed /\ step \notin {"signal", "write_failure", "masked"} /\ failed' = TRUE
    /\ step' = IF Fault = "Quiet" THEN "lost" ELSE observerStep(FALSE, FALSE, feed)
    /\ UNCHANGED <<committed, feed, writing, cancelled, seen, display>>
Read ==
    /\ step \notin {"lost", "signal", "write_failure", "masked"}
    /\ step' = observerStep(TRUE, committed, feed)
    /\ cancelled' = (step' = "signal" /\ (~writing \/ Fault # "Stall"))
    /\ UNCHANGED <<committed, feed, failed, writing, seen, display>>
FinishWrite ==
    /\ writing /\ writing' = FALSE
    /\ UNCHANGED <<committed, feed, failed, step, cancelled, seen, display>>
Notice ==
    /\ committed /\ seen = "running" /\ seen' = "stopping" /\ display' = seen'
    /\ UNCHANGED <<committed, feed, failed, step, writing, cancelled>>
Settle ==
    /\ cancelled /\ step = "signal" /\ ~writing /\ seen # "interrupted"
    /\ seen' = "interrupted" /\ display' = seen'
    /\ UNCHANGED <<committed, feed, failed, step, writing, cancelled>>
Refresh ==
    /\ seen # "running"
    /\ display' = IF (Fault = "Reopen" /\ seen = "interrupted")
                  \/ (Fault = "Blink" /\ seen = "stopping")
                  \/ ~preserveFeedback(TRUE, seen = "interrupted", seen = "stopping", FALSE, FALSE)
                  THEN "running" ELSE display
    /\ UNCHANGED <<committed, feed, failed, step, writing, cancelled, seen>>
FailWrite ==
    /\ writing /\ cancelled /\ step = "signal"
    /\ writing' = FALSE
    /\ step' = IF Fault = "Mask" THEN "masked" ELSE drainOutcome(TRUE, FALSE)
    /\ UNCHANGED <<committed, feed, failed, cancelled, seen, display>>
WriteFailureVisible == step # "masked"
Next == FailWrite \/ Commit \/ FailRead \/ Read \/ FinishWrite \/ Notice \/ Settle \/ Refresh
Spec == Init /\ [][Next]_vars
RetryArmed == step # "lost"
SignalBeforeDrain == step = "signal" => cancelled
OnlyCommitted == cancelled => committed
StableFeedback == display = seen
====
