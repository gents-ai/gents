---------------------- MODULE PackServiceLifecycle ----------------------
\* lean: ToolPolicy.PluginServiceLifecycle.prepareDecision, ToolPolicy.PluginServiceLifecycle.reconcileDecision, ToolPolicy.PluginServiceLifecycle.publishDecision
\* crates: gents-plugin-exec, gents, gents-host
\* Models concurrent prepare(), proactive pack reconciliation (including
\* invalidating in-flight startups), explicit recycle, unexpected service exit
\* with serialized cleanup, and runtime shutdown over a pack-owned service slot.
EXTENDS Naturals, LeanDecision_ToolPolicy_PluginServiceLifecycle

CONSTANTS
  RespectShutdown,
  RevalidateBeforePublish,
  ObserveCrashBeforeRestart

VARIABLES
  phase,
  recycles,
  installed,
  cached,
  cachedSpecMatch,
  inFlight,
  inFlightValid,
  startedAfterShutdown,
  blindCrashRestart,
  invalidOrShutdownPublish

vars == <<
  phase, recycles, installed, cached, cachedSpecMatch,
  inFlight, inFlightValid, startedAfterShutdown,
  blindCrashRestart, invalidOrShutdownPublish
>>

Init ==
  /\ phase = "active"
  /\ recycles = 0
  /\ installed = "current"
  /\ cached = "absent"
  /\ cachedSpecMatch = TRUE
  /\ inFlight = FALSE
  /\ inFlightValid = TRUE
  /\ startedAfterShutdown = FALSE
  /\ blindCrashRestart = FALSE
  /\ invalidOrShutdownPublish = FALSE

EffectivePrepare(p, c, m) ==
  LET decision == prepareDecision(p, c, m, TRUE)
  IN IF ~RespectShutdown /\ p = "shutting_down"
        THEN "start"
     ELSE IF ~ObserveCrashBeforeRestart /\ decision = "report_exited"
        THEN "start"
     ELSE decision

\* A tool call enters prepare() when no other startup/cleanup holds the slot.
Prepare ==
  /\ ~inFlight
  /\ LET action == EffectivePrepare(phase, cached, cachedSpecMatch)
     IN \/ /\ action = "reuse"
           /\ UNCHANGED vars
        \/ /\ action = "reject_shutting_down"
           /\ UNCHANGED vars
        \/ /\ action = "report_exited"
           /\ cached' = "absent"
           /\ cachedSpecMatch' = TRUE
           /\ UNCHANGED <<phase, recycles, installed, inFlight, inFlightValid,
                          startedAfterShutdown, blindCrashRestart, invalidOrShutdownPublish>>
        \/ /\ action = "start"
           /\ inFlight' = TRUE
           /\ inFlightValid' = TRUE
           /\ startedAfterShutdown' = (startedAfterShutdown \/ phase = "shutting_down")
           /\ blindCrashRestart' = (blindCrashRestart \/ (cached = "exited" /\ cachedSpecMatch))
           /\ cached' = "absent"
           /\ cachedSpecMatch' = TRUE
           /\ UNCHANGED <<phase, recycles, installed, invalidOrShutdownPublish>>

\* An out-of-lock service startup finishes readiness and attempts to publish.
FinishStart ==
  /\ inFlight
  /\ LET action == IF RevalidateBeforePublish
                      THEN publishDecision(phase, inFlightValid)
                      ELSE "publish"
     IN IF action = "publish"
           THEN /\ cached' = "live"
                /\ cachedSpecMatch' = (installed = "current")
                /\ inFlight' = FALSE
                /\ inFlightValid' = TRUE
                /\ invalidOrShutdownPublish' =
                     (invalidOrShutdownPublish \/ phase = "shutting_down" \/ ~inFlightValid)
                /\ UNCHANGED <<phase, recycles, installed, startedAfterShutdown, blindCrashRestart>>
           ELSE /\ inFlight' = FALSE
                /\ inFlightValid' = TRUE
                /\ UNCHANGED <<phase, recycles, installed, cached, cachedSpecMatch,
                               startedAfterShutdown, blindCrashRestart, invalidOrShutdownPublish>>

\* Unexpected process exit between calls.
ServiceCrash ==
  /\ cached = "live"
  /\ cached' = "exited"
  /\ UNCHANGED <<phase, recycles, installed, cachedSpecMatch, inFlight, inFlightValid,
                 startedAfterShutdown, blindCrashRestart, invalidOrShutdownPublish>>

\* Pack upgrade, revocation, or uninstall on disk.
PackChanges ==
  /\ phase = "active"
  /\ installed = "current"
  /\ \E nextState \in {"changed", "missing", "unauthorized"}:
       /\ installed' = nextState
       /\ cachedSpecMatch' = IF cached = "absent" THEN TRUE ELSE FALSE
       /\ UNCHANGED <<phase, recycles, cached, inFlight, inFlightValid,
                      startedAfterShutdown, blindCrashRestart, invalidOrShutdownPublish>>

\* Proactive background pack reconciliation retires obsolete entries AND
\* invalidates any matching in-flight startup reservation.
Reconcile ==
  /\ (cached # "absent" \/ (inFlight /\ inFlightValid))
  /\ reconcileDecision(phase, installed) = "retire"
  /\ cached' = "absent"
  /\ cachedSpecMatch' = TRUE
  /\ inFlightValid' = IF inFlight THEN FALSE ELSE inFlightValid
  /\ installed' = IF installed = "changed" THEN "current" ELSE installed
  /\ UNCHANGED <<phase, recycles, inFlight, startedAfterShutdown,
                 blindCrashRestart, invalidOrShutdownPublish>>

\* Explicit authenticated recycle (e.g. Desktop reopen or operator control).
Recycle ==
  /\ phase = "active"
  /\ recycles < 2
  /\ recycles' = recycles + 1
  /\ cached' = "absent"
  /\ cachedSpecMatch' = TRUE
  /\ inFlightValid' = IF inFlight THEN FALSE ELSE inFlightValid
  /\ UNCHANGED <<phase, installed, inFlight, startedAfterShutdown,
                 blindCrashRestart, invalidOrShutdownPublish>>

\* Runtime shutdown is always reachable regardless of prior recycles.
Shutdown ==
  /\ phase = "active"
  /\ phase' = "shutting_down"
  /\ cached' = "absent"
  /\ cachedSpecMatch' = TRUE
  /\ inFlightValid' = IF inFlight THEN FALSE ELSE inFlightValid
  /\ UNCHANGED <<recycles, installed, inFlight, startedAfterShutdown,
                 blindCrashRestart, invalidOrShutdownPublish>>

Next ==
  Prepare \/ FinishStart \/ ServiceCrash \/ PackChanges \/ Reconcile \/ Recycle \/ Shutdown

Spec == Init /\ [][Next]_vars

\* Invariants (independent of safeguard constants):
NoLiveServiceAfterShutdown ==
  ~startedAfterShutdown /\ (phase = "shutting_down" => cached # "live")

NoStaleOrShutdownPublish ==
  ~invalidOrShutdownPublish

CrashReportedBeforeRestart ==
  ~blindCrashRestart

=============================================================================
