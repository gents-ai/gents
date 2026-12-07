---- MODULE ShutdownProbeReadiness ----
\* lean: none
\* crates: gents, gents-toolcalls, gents-tools
(***************************************************************************)
(* `runtime_shutdown_terminates_a_spawned_background_process` must observe  *)
(* that its probe started before it can assert the runtime killed it        *)
(* (#4554).                                                                 *)
(*                                                                          *)
(* Actors and their atomic steps, from the code:                           *)
(*  - Child (`spawn_process`'s spawned `bash`): its row is admitted, then   *)
(*    the probe may start (opens the gate's read end under a read-only      *)
(*    seatbelt profile and prints its readiness line) or the call may end   *)
(*    first. A bounded command the host refuses (credential capture, #4553, *)
(*    `command_guard_error`) ends `failed` with no process behind the row.  *)
(*  - Probe: opens the gate read end, then blocks in `read` until the gate  *)
(*    opens or the runtime kills it. Its reading open is the only readiness *)
(*    signal the sandboxed probe can give.                                  *)
(*  - Observer (the test): re-reads the row on each `AgentToolCall` change  *)
(*    (`Reobserve`), stops when its predicate (`Waited`) holds, and then    *)
(*    takes the gate's write end (`Attach`).                                *)
(*                                                                          *)
(* `Wait` is the row predicate: `Running` is the fix, `AnyState` the code   *)
(* before it, which accepted a row in any state, so a refused call settled  *)
(* the wait with no probe behind it.                                        *)
(*                                                                          *)
(* `Attach` is how the write end is taken. `Blocking` is an uncancellable   *)
(* `open` that parks while no reader holds the gate; the suite's deadline   *)
(* cannot cancel it, so the test sits in `__open` until the harness kills   *)
(* it. `NonBlocking` is `O_NONBLOCK`, which returns ENXIO instead of parking *)
(* while no reader waits, so the waiter stays cancellable and can fail      *)
(* naming the state it saw.                                                 *)
(*                                                                          *)
(* `StallFails` is the suite-wide hang ceiling: once the row has not moved  *)
(* for `Ceiling` ticks the wait ends naming the last state.                *)
(*                                                                          *)
(* Properties: `ObservesStarted` (the kill is asserted only after the probe *)
(* was seen running), `Releases` (a wait that runs out is released), and    *)
(* `FailsNamingTheState` (a released wait names the ended row). The two    *)
(* safeguards are the running-state wait and the non-blocking attach; each  *)
(* red configuration drops the attach, and both hazards end in the same     *)
(* parked `open` because the wait that roused accepted a row with no reader: *)
(* `ParkedOpen` (the refused call: the any-state wait settled it) and        *)
(* `StalledOpen` (a running row whose probe never attached).               *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
  Wait,      \* "running" | "any"
  Attach,    \* "nonblocking" | "blocking"
  Ceiling    \* ticks without a row change before the wait fails

VARIABLES
  child,      \* "absent" | "running" | "failed"
  probe,      \* "none" | "reading" | "killed"
  gateOpen,   \* the observer holds the gate's write end
  observer,   \* "waiting" | "attached" | "parked" | "done" | "failed"
  sawRunning, \* the observer saw the child's `running` state
  ticks       \* ticks the observer has waited without a row change

vars == <<child, probe, gateOpen, observer, sawRunning, ticks>>

\* The observer's row predicate. The code before the fix accepted any state.
Waited == IF Wait = "running" THEN child = "running" ELSE child # "absent"

Init ==
  /\ child = "absent"
  /\ probe = "none"
  /\ gateOpen = FALSE
  /\ observer = "waiting"
  /\ sawRunning = FALSE
  /\ ticks = 0

\* The spawned child starts and its probe opens the gate's read end.
ChildStarts ==
  /\ child = "absent"
  /\ child' = "running"
  /\ probe' = "reading"
  /\ UNCHANGED <<gateOpen, observer, sawRunning, ticks>>

\* The spawned child starts but its probe never reaches the gate: a running
\* row with no reader, the shape a slow or failed probe leaves.
ChildStartsSilent ==
  /\ child = "absent"
  /\ child' = "running"
  /\ probe' = "none"
  /\ UNCHANGED <<gateOpen, observer, sawRunning, ticks>>

\* A refused bounded command ends the row before any process exists.
ChildRefused ==
  /\ child = "absent"
  /\ child' = "failed"
  /\ UNCHANGED <<probe, gateOpen, observer, sawRunning, ticks>>

\* The running child's probe ends before it opens the gate (it failed to
\* attach), leaving a running row with no reader.
ProbeLost ==
  /\ child = "running" /\ probe = "none"
  /\ probe' = "killed"
  /\ UNCHANGED <<child, gateOpen, observer, sawRunning, ticks>>

\* A row change the predicate accepts.
Observe ==
  /\ observer = "waiting" /\ Waited
  /\ observer' = "attached"
  /\ sawRunning' = (child = "running")
  /\ UNCHANGED <<child, probe, gateOpen, ticks>>

\* A row change the predicate rejects: keep waiting for the next event.
Reobserve ==
  /\ observer = "waiting" /\ ~Waited /\ ticks < Ceiling
  /\ ticks' = ticks + 1
  /\ UNCHANGED <<child, probe, gateOpen, observer, sawRunning>>

\* Nothing moved for the hang ceiling: fail naming the row's state.
StallFails ==
  /\ observer = "waiting" /\ ~Waited /\ ticks = Ceiling
  /\ observer' = "failed"
  /\ UNCHANGED <<child, probe, gateOpen, sawRunning, ticks>>

\* The non-blocking write open succeeds exactly when a reader holds the gate.
AttachNonBlocking ==
  /\ Attach = "nonblocking" /\ observer = "attached" /\ gateOpen = FALSE
  /\ (IF Waited /\ probe = "reading" THEN gateOpen' = TRUE ELSE gateOpen' = FALSE)
  /\ observer' = (IF Waited /\ probe = "reading" THEN "done" ELSE "failed")
  /\ UNCHANGED <<child, probe, sawRunning, ticks>>

\* The blocking write open returns when a reader holds the gate...
AttachBlockingRendezvous ==
  /\ Attach = "blocking" /\ observer = "attached" /\ gateOpen = FALSE
  /\ probe = "reading"
  /\ gateOpen' = TRUE
  /\ observer' = "done"
  /\ UNCHANGED <<child, probe, sawRunning, ticks>>

\* ...and parks forever when none does, which no deadline can cancel.
AttachBlockingParks ==
  /\ Attach = "blocking" /\ observer = "attached" /\ gateOpen = FALSE
  /\ probe # "reading"
  /\ observer' = "parked"
  /\ UNCHANGED <<child, probe, gateOpen, sawRunning, ticks>>

\* The runtime kills the probe the observer attached the gate to.
Kill ==
  /\ probe = "reading" /\ gateOpen
  /\ probe' = "killed"
  /\ UNCHANGED <<child, gateOpen, observer, sawRunning, ticks>>

Next == ChildStarts \/ ChildStartsSilent \/ ChildRefused \/ ProbeLost
        \/ Observe \/ Reobserve \/ StallFails
        \/ AttachNonBlocking \/ AttachBlockingRendezvous \/ AttachBlockingParks
        \/ Kill

Spec == Init /\ [][Next]_vars
        /\ WF_vars(ChildStarts) /\ WF_vars(ChildStartsSilent)
        /\ WF_vars(Observe) /\ WF_vars(Reobserve) /\ WF_vars(StallFails)
        /\ WF_vars(AttachNonBlocking)
        /\ WF_vars(AttachBlockingRendezvous)
        /\ WF_vars(Kill)

TypeOK ==
  /\ child \in {"absent", "running", "failed"}
  /\ probe \in {"none", "reading", "killed"}
  /\ gateOpen \in BOOLEAN
  /\ observer \in {"waiting", "attached", "parked", "done", "failed"}
  /\ sawRunning \in BOOLEAN
  /\ ticks \in 0..Ceiling

\* The kill is asserted only after the probe was seen running.
ObservesStarted == observer = "done" => sawRunning

\* A wait that runs out is released: no run parks instead of ending.
Releases == <>(observer = "done" \/ observer = "failed")

\* A failed wait has something to report: a row it read (its state, whether
\* running, ended or still pending) or the stall ceiling's last state.
FailsNamingTheState ==
  /\ observer = "failed" => (child # "absent" \/ ticks = Ceiling)

====
