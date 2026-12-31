---- MODULE ShutdownDrainClock ----
\* lean: RuntimeReconcile.InFlightSelection.ownedWorkFailureAction
\* crates: gents
\* models: StreamBatch.plan
\* The first chunk is durable and the second is fresh reasoning. Its batch
\* deadline is 25 minutes after the last std::time::Instant. The idle sweep
\* fixture advances its nuclei clock by an hour and resume retains the offset.
\* Only on a shared runtime can this make the drive's sleep_until ready.
\* During a pending timer append, during_write polls the provider too. Its
\* third poll signals the test even though the drive already chose a write.
EXTENDS LeanDecision_RuntimeReconcile_InFlightSelection

CONSTANT IsolatedSweep
VARIABLES advanced, drive, signalled, armed, outcome
vars == <<advanced, drive, signalled, armed, outcome>>

Init ==
  /\ advanced = FALSE /\ drive = "select"
  /\ signalled = FALSE /\ armed = FALSE /\ outcome = "pending"

SweepAdvance ==
  /\ ~advanced /\ advanced' = TRUE
  /\ UNCHANGED <<drive, signalled, armed, outcome>>

TimerDue == advanced /\ ~IsolatedSweep

StartTimerFlush ==
  /\ drive = "select" /\ TimerDue /\ ~signalled
  /\ drive' = "timer"
  /\ UNCHANGED <<advanced, signalled, armed, outcome>>

ProviderPoll ==
  /\ ~signalled
  /\ (drive = "timer" \/ (drive = "select" /\ ~TimerDue))
  /\ signalled' = TRUE
  /\ UNCHANGED <<advanced, drive, armed, outcome>>

\* Once the test observes the signal it holds the pinned process until it
\* arms the first-mutation fault and sends shutdown, with no poll in between.
Shutdown ==
  /\ signalled /\ ~armed
  /\ armed' = TRUE
  /\ UNCHANGED <<advanced, drive, signalled, outcome>>

StartDrain ==
  /\ drive = "select" /\ armed
  /\ drive' = "drain"
  /\ UNCHANGED <<advanced, signalled, armed, outcome>>

FailAppend ==
  /\ armed /\ drive \in {"timer", "drain"} /\ outcome = "pending"
  /\ outcome' = ownedWorkFailureAction(drive = "drain", FALSE, "permanent")
  /\ UNCHANGED <<advanced, drive, signalled, armed>>

Next == SweepAdvance \/ StartTimerFlush \/ ProviderPoll \/ Shutdown
        \/ StartDrain \/ FailAppend \/ (outcome # "pending" /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars
FaultReachesDrain == outcome \in {"pending", "drain_failed"}
====
