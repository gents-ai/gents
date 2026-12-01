---- MODULE PluginHttpCancellation ----
\* lean: Pack.BrowserWorker.preparedAction, Pack.HttpCancellation.cancellationAction
\* crates: gents-pack, gents-toolcalls
\* paths: core-packs/web/worker/browser_worker.py
EXTENDS LeanDecision_Pack_BrowserWorker, LeanDecision_Pack_HttpCancellation

\* A plugin arms a same-origin HTTP stop before submitting a prepared job.
\* The host owns the request until it reads a completed guest result with a
\* terminal receipt. Worker start and stop may arrive in either order.
CONSTANTS RequireArm, CheckOrigin, RequireTerminal, DisarmTerminal, SendStop
VARIABLES originAllowed, armed, registered, submitted, started,
           invocation, confirmed, stopQueued, stopDelivered, worker

vars == <<originAllowed, armed, registered, submitted, started,
          invocation, confirmed, stopQueued, stopDelivered, worker>>

Init ==
  /\ originAllowed \in BOOLEAN
  /\ armed = FALSE
  /\ registered = FALSE
  /\ submitted = FALSE
  /\ started = FALSE
  /\ invocation = "open"
  /\ confirmed = FALSE
  /\ stopQueued = FALSE
  /\ stopDelivered = FALSE
  /\ worker = "prepared"

Arm ==
  /\ invocation = "open"
  /\ cancellationAction("register", armed, originAllowed \/ ~CheckOrigin, TRUE, FALSE) = "arm"
  /\ armed' = TRUE
  /\ registered' = TRUE
  /\ UNCHANGED <<originAllowed, submitted, started, invocation, confirmed, stopQueued, stopDelivered, worker>>

Submit ==
  /\ invocation = "open" /\ ~submitted
  /\ armed \/ ~RequireArm
  /\ submitted' = TRUE
  /\ UNCHANGED <<originAllowed, armed, registered, started, invocation, confirmed, stopQueued, stopDelivered, worker>>

DeliverStart ==
  /\ submitted /\ ~started
  /\ started' = TRUE
  /\ worker' = IF preparedAction("start", worker = "prepared") = "claim" THEN "running" ELSE worker
  /\ UNCHANGED <<originAllowed, armed, registered, submitted, invocation, confirmed, stopQueued, stopDelivered>>

WorkerFinish ==
  /\ worker = "running"
  /\ worker' = "terminal"
  /\ UNCHANGED <<originAllowed, armed, registered, submitted, started, invocation, confirmed, stopQueued, stopDelivered>>

Close ==
  /\ invocation = "open"
  /\ \E terminal \in BOOLEAN:
    /\ terminal => worker = "terminal"
    /\ invocation' = "closed"
    /\ confirmed' = terminal
    /\ LET evidence == (terminal /\ DisarmTerminal) \/ ~RequireTerminal
       IN armed' = (armed /\ cancellationAction("close", armed, FALSE, FALSE, evidence) # "disarm")
  /\ UNCHANGED <<originAllowed, registered, submitted, started, stopQueued, stopDelivered, worker>>

Drop ==
  /\ invocation # "dropped"
  /\ invocation' = "dropped"
  /\ stopQueued' = (cancellationAction("abandon", armed /\ SendStop, FALSE, FALSE, FALSE) = "send")
  /\ UNCHANGED <<originAllowed, armed, registered, submitted, started, confirmed, stopDelivered, worker>>

DeliverStop ==
  /\ stopQueued /\ ~stopDelivered
  /\ stopDelivered' = TRUE
  /\ worker' = IF worker = "terminal" THEN worker ELSE "cancelled"
  /\ UNCHANGED <<originAllowed, armed, registered, submitted, started, invocation, confirmed, stopQueued>>

Next == Arm \/ Submit \/ DeliverStart \/ WorkerFinish \/ Close \/ Drop \/ DeliverStop
Spec == Init /\ [][Next]_vars /\ WF_vars(DeliverStop)

SubmissionHasCancellation == submitted => registered
CancellationKeepsOrigin == registered => originAllowed
UnconfirmedReleaseSendsStop == (invocation = "dropped" /\ registered /\ ~confirmed) => stopQueued
ConfirmedReleaseIsQuiet == confirmed => ~stopQueued
AbandonedSubmissionStops ==
  (invocation = "dropped" /\ submitted /\ ~confirmed) ~> (worker \in {"terminal", "cancelled"})
====
