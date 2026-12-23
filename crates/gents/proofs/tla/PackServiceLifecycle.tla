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
  retiring,
  pendingCrash,
  startedAfterShutdown,
  blindCrashRestart,
  invalidOrShutdownPublish

vars == <<
  phase, recycles, installed, cached, cachedSpecMatch,
  inFlight, inFlightValid, retiring, pendingCrash,
  startedAfterShutdown, blindCrashRestart, invalidOrShutdownPublish
>>

Init ==
  /\ phase = "active"
  /\ recycles = 0
  /\ installed = "current"
  /\ cached = "absent"
  /\ cachedSpecMatch = TRUE
  /\ inFlight = FALSE
  /\ inFlightValid = TRUE
  /\ retiring = FALSE
  /\ pendingCrash = FALSE
  /\ startedAfterShutdown = FALSE
  /\ blindCrashRestart = FALSE
  /\ invalidOrShutdownPublish = FALSE

EffectiveCached ==
  IF cached = "absent" /\ pendingCrash THEN "exited" ELSE cached

EffectiveSpecMatch ==
  IF cached = "absent" /\ pendingCrash THEN TRUE ELSE cachedSpecMatch

EffectivePrepare(p, c, m) ==
  LET decision == prepareDecision(p, c, m, TRUE)
  IN IF ~RespectShutdown /\ p = "shutting_down"
        THEN "start"
     ELSE IF ~ObserveCrashBeforeRestart /\ decision = "report_exited"
        THEN "start"
     ELSE decision

\* A tool call enters prepare() when no startup or retirement holds the slot.
Prepare ==
  /\ ~inFlight
  /\ ~retiring
  /\ LET c == EffectiveCached
         m == EffectiveSpecMatch
         action == EffectivePrepare(phase, c, m)
     IN \/ /\ action = "reuse"
           /\ UNCHANGED vars
        \/ /\ action = "reject_shutting_down"
           /\ UNCHANGED vars
        \/ /\ action = "report_exited"
           /\ cached' = "absent"
           /\ cachedSpecMatch' = TRUE
           /\ pendingCrash' = FALSE
           /\ UNCHANGED <<phase, recycles, installed, inFlight, inFlightValid, retiring,
                          startedAfterShutdown, blindCrashRestart, invalidOrShutdownPublish>>
        \/ /\ action = "start"
           /\ inFlight' = TRUE
           /\ inFlightValid' = TRUE
           /\ startedAfterShutdown' = (startedAfterShutdown \/ phase = "shutting_down")
           /\ blindCrashRestart' = (blindCrashRestart \/ (c = "exited" /\ m))
           /\ cached' = "absent"
           /\ cachedSpecMatch' = TRUE
           /\ pendingCrash' = FALSE
           /\ UNCHANGED <<phase, recycles, installed, retiring, invalidOrShutdownPublish>>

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
                /\ UNCHANGED <<phase, recycles, installed, retiring, pendingCrash,
                               startedAfterShutdown, blindCrashRestart>>
           ELSE /\ inFlight' = FALSE
                /\ inFlightValid' = TRUE
                /\ UNCHANGED <<phase, recycles, installed, cached, cachedSpecMatch,
                               retiring, pendingCrash, startedAfterShutdown,
                               blindCrashRestart, invalidOrShutdownPublish>>

\* Asynchronous retirement finishes terminating and reaping the service process.
FinishRetire ==
  /\ retiring
  /\ retiring' = FALSE
  /\ UNCHANGED <<phase, recycles, installed, cached, cachedSpecMatch,
                 inFlight, inFlightValid, pendingCrash, startedAfterShutdown,
                 blindCrashRestart, invalidOrShutdownPublish>>

\* Unexpected process exit between calls.
ServiceCrash ==
  /\ cached = "live"
  /\ cached' = "exited"
  /\ UNCHANGED <<phase, recycles, installed, cachedSpecMatch, inFlight, inFlightValid,
                 retiring, pendingCrash, startedAfterShutdown, blindCrashRestart,
                 invalidOrShutdownPublish>>

\* Pack upgrade, revocation, or uninstall on disk.
PackChanges ==
  /\ phase = "active"
  /\ installed = "current"
  /\ \E nextState \in {"changed", "missing", "unauthorized"}:
       /\ installed' = nextState
       /\ cachedSpecMatch' = IF cached = "absent" THEN TRUE ELSE FALSE
       /\ UNCHANGED <<phase, recycles, cached, inFlight, inFlightValid, retiring,
                      pendingCrash, startedAfterShutdown, blindCrashRestart,
                      invalidOrShutdownPublish>>

\* Proactive background pack reconciliation retires obsolete entries AND
\* invalidates any matching in-flight startup reservation.
Reconcile ==
  /\ (cached # "absent" \/ pendingCrash \/ (inFlight /\ inFlightValid))
  /\ reconcileDecision(phase, installed) = "retire"
  /\ retiring' = (retiring \/ cached = "live")
  /\ cached' = "absent"
  /\ cachedSpecMatch' = TRUE
  /\ pendingCrash' = FALSE
  /\ inFlightValid' = IF inFlight THEN FALSE ELSE inFlightValid
  /\ installed' = IF installed = "changed" THEN "current" ELSE installed
  /\ UNCHANGED <<phase, recycles, inFlight, startedAfterShutdown,
                 blindCrashRestart, invalidOrShutdownPublish>>

\* Explicit authenticated recycle (e.g. Desktop reopen or operator control).
\* Preserves crash-report obligations for already-exited services.
Recycle ==
  /\ phase = "active"
  /\ recycles < 2
  /\ recycles' = recycles + 1
  /\ retiring' = (retiring \/ cached = "live")
  /\ pendingCrash' = (pendingCrash \/ (cached = "exited" /\ cachedSpecMatch))
  /\ cached' = "absent"
  /\ cachedSpecMatch' = TRUE
  /\ inFlightValid' = IF inFlight THEN FALSE ELSE inFlightValid
  /\ UNCHANGED <<phase, installed, inFlight, startedAfterShutdown,
                 blindCrashRestart, invalidOrShutdownPublish>>

\* Runtime shutdown is always reachable regardless of prior recycles.
Shutdown ==
  /\ phase = "active"
  /\ phase' = "shutting_down"
  /\ retiring' = (retiring \/ cached = "live")
  /\ cached' = "absent"
  /\ cachedSpecMatch' = TRUE
  /\ pendingCrash' = FALSE
  /\ inFlightValid' = IF inFlight THEN FALSE ELSE inFlightValid
  /\ UNCHANGED <<recycles, installed, inFlight, startedAfterShutdown,
                 blindCrashRestart, invalidOrShutdownPublish>>

Next ==
  Prepare \/ FinishStart \/ FinishRetire \/ ServiceCrash \/ PackChanges \/ Reconcile \/ Recycle \/ Shutdown

Spec == Init /\ [][Next]_vars

\* Invariants (independent of safeguard constants):
NoLiveServiceAfterShutdown ==
  ~startedAfterShutdown /\ (phase = "shutting_down" => cached # "live")

NoStaleOrShutdownPublish ==
  ~invalidOrShutdownPublish

CrashReportedBeforeRestart ==
  ~blindCrashRestart

=============================================================================
