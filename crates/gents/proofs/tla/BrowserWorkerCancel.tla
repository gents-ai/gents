---- MODULE BrowserWorkerCancel ----
\* lean: Pack.BrowserWorker.jobAction
\* crates: none
\* paths: core-packs/web/worker/browser_worker.py
EXTENDS LeanDecision_Pack_BrowserWorker

\* A worker owns a subprocess, a cancel latch and a terminal result.
\* Admission's session lock remains held until the subprocess has stopped.
\* The HTTP cancel handler and the worker serialize launch and result
\* publication using the job lock. The interpreter marks entry to model
\* code before it can be stopped by cancellation or finish on its own.
CONSTANTS FenceLaunch, RetainTerminal, ReportCancel, StopProcess
VARIABLES process, requested, started, result, lateLaunch, acceptedAfterFinish

vars == <<process, requested, started, result, lateLaunch, acceptedAfterFinish>>
finished == result # "pending"

Init ==
  /\ process = "unlaunched"
  /\ requested = FALSE
  /\ started = FALSE
  /\ result = "pending"
  /\ lateLaunch = FALSE
  /\ acceptedAfterFinish = FALSE

Launch ==
  /\ process = "unlaunched" /\ ~finished
  /\ jobAction("launch", finished, FenceLaunch /\ requested, started) = "launch"
  /\ process' = "live"
  /\ lateLaunch' = requested
  /\ UNCHANGED <<requested, started, result, acceptedAfterFinish>>

EnterCode ==
  /\ process = "live" /\ ~started
  /\ started' = TRUE
  /\ UNCHANGED <<process, requested, result, lateLaunch, acceptedAfterFinish>>

Exit ==
  /\ process = "live"
  /\ process' = "exited"
  /\ UNCHANGED <<requested, started, result, lateLaunch, acceptedAfterFinish>>

Stop ==
  /\ StopProcess /\ requested
  /\ Exit

Cancel ==
  /\ ~requested
  /\ jobAction("cancel", RetainTerminal /\ finished, requested, started) = "signal"
  /\ requested' = TRUE
  /\ acceptedAfterFinish' = finished
  /\ UNCHANGED <<process, started, result, lateLaunch>>

Publish ==
  /\ ~finished /\ process # "live"
  /\ result' = jobAction("finish", finished, ReportCancel /\ requested, started)
  /\ UNCHANGED <<process, requested, started, lateLaunch, acceptedAfterFinish>>

Next == Launch \/ EnterCode \/ Exit \/ Stop \/ Cancel \/ Publish
Spec == Init /\ [][Next]_vars /\ WF_vars(Stop)

NoLateLaunch == ~lateLaunch
TerminalCancelRetained == ~acceptedAfterFinish
AcceptedCancelReported ==
  (finished /\ requested /\ ~acceptedAfterFinish) =>
    result = (IF started THEN "cancelled_after_code" ELSE "cancelled_before_code")
CancellationStopsProcess == (requested /\ process = "live") ~> (process = "exited")
====
