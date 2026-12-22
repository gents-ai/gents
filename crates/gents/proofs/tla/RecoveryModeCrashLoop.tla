---- MODULE RecoveryModeCrashLoop ----
\* lean: none
\* crates: gents, gents-host, gents-service
\* models: Recovery.Mode.postureAfterExit, Recovery.Mode.nextBootPosture, Recovery.Mode.postureAfterSoak, Recovery.Mode.promoteFromRecovery
EXTENDS Naturals

\* Interleaving of the OS service supervisor, the runtime process (including
\* hard SIGKILL/OOM crashes before clean shutdown), the persisted boot sentinel,
\* and operator quarantine/promotion actions.
\*
\* Safeguards, each toggled by one constant:
\* - `EnforceCrashThreshold`: transitions Normal -> Recovery once consecutive
\*   unclean exits reach `CrashThreshold`.
\* - `EnforceTrialFallback`: returns NormalTrial -> Recovery immediately on a
\*   single unclean exit during probation.
\* - `EnforceRecoveryFencing`: keeps execution surfaces disabled while in
\*   Recovery Mode.

CONSTANTS
  CrashThreshold,
  MaxCrashes,
  EnforceCrashThreshold,
  EnforceTrialFallback,
  EnforceRecoveryFencing

VARIABLES
  posture,            \* "Normal" | "Recovery" | "NormalTrial"
  processState,       \* "Stopped" | "Booting" | "Running"
  sentinelUnclean,    \* TRUE once boot sentinel is written until clean shutdown
  uncleanStreak,      \* consecutive unclean exits observed
  fullBootCrashes,    \* consecutive unclean exits while in Normal full boot
  totalCrashes,       \* bounded crash budget for finite-state TLC exploration
  executionActive,    \* TRUE when fenced execution surfaces are running
  quarantineApplied,  \* TRUE once operator quarantined a culprit in Recovery
  trialCrashed        \* TRUE when a NormalTrial boot crashed and awaited supervisor classification

vars == <<
  posture,
  processState,
  sentinelUnclean,
  uncleanStreak,
  fullBootCrashes,
  totalCrashes,
  executionActive,
  quarantineApplied,
  trialCrashed
>>

Init ==
  /\ posture = "Normal"
  /\ processState = "Stopped"
  /\ sentinelUnclean = FALSE
  /\ uncleanStreak = 0
  /\ fullBootCrashes = 0
  /\ totalCrashes = 0
  /\ executionActive = FALSE
  /\ quarantineApplied = FALSE
  /\ trialCrashed = FALSE

\* Supervisor observes an uncleared sentinel from a prior crash and computes
\* the next posture before starting the runtime.
SupervisorStart ==
  /\ processState = "Stopped"
  /\ IF sentinelUnclean
       THEN
         LET nextStreak == uncleanStreak + 1
             nextPosture ==
               IF posture = "NormalTrial" THEN
                 IF EnforceTrialFallback THEN "Recovery" ELSE "NormalTrial"
               ELSE IF posture = "Normal" THEN
                 IF EnforceCrashThreshold /\ nextStreak >= CrashThreshold
                   THEN "Recovery"
                   ELSE "Normal"
               ELSE "Recovery"
         IN
           /\ posture' = nextPosture
           /\ uncleanStreak' = nextStreak
           /\ fullBootCrashes' = IF posture = "Normal" THEN fullBootCrashes + 1 ELSE fullBootCrashes
           /\ trialCrashed' = (posture = "NormalTrial" /\ nextPosture # "Recovery")
           /\ sentinelUnclean' = TRUE
           /\ processState' = "Booting"
           /\ UNCHANGED <<totalCrashes, executionActive, quarantineApplied>>
       ELSE
         /\ sentinelUnclean' = TRUE
         /\ processState' = "Booting"
         /\ trialCrashed' = FALSE
         /\ UNCHANGED <<posture, uncleanStreak, fullBootCrashes, totalCrashes, executionActive, quarantineApplied>>

\* Runtime finishes ordered startup_recovery sweeps and enters Running.
RuntimeFinishBoot ==
  /\ processState = "Booting"
  /\ processState' = "Running"
  /\ executionActive' =
       IF posture = "Recovery"
         THEN ~EnforceRecoveryFencing
         ELSE TRUE
  /\ UNCHANGED <<posture, sentinelUnclean, uncleanStreak, fullBootCrashes, totalCrashes, quarantineApplied, trialCrashed>>

\* Hard crash (panic, OOM, SIGKILL) during Booting or Running leaves sentinelUnclean = TRUE.
RuntimeCrash ==
  /\ processState \in {"Booting", "Running"}
  /\ totalCrashes < MaxCrashes
  /\ processState' = "Stopped"
  /\ executionActive' = FALSE
  /\ totalCrashes' = totalCrashes + 1
  /\ UNCHANGED <<posture, sentinelUnclean, uncleanStreak, fullBootCrashes, quarantineApplied, trialCrashed>>

\* Clean shutdown clears the sentinel and resets the unclean streak.
RuntimeCleanShutdown ==
  /\ processState = "Running"
  /\ processState' = "Stopped"
  /\ sentinelUnclean' = FALSE
  /\ uncleanStreak' = 0
  /\ fullBootCrashes' = 0
  /\ executionActive' = FALSE
  /\ trialCrashed' = FALSE
  /\ UNCHANGED <<posture, totalCrashes, quarantineApplied>>

\* NormalTrial graduates to Normal after completing the stability soak.
TrialSoakPasses ==
  /\ processState = "Running"
  /\ posture = "NormalTrial"
  /\ posture' = "Normal"
  /\ uncleanStreak' = 0
  /\ fullBootCrashes' = 0
  /\ trialCrashed' = FALSE
  /\ UNCHANGED <<processState, sentinelUnclean, totalCrashes, executionActive, quarantineApplied>>

\* Operator applies quarantine while inspecting Recovery Mode.
OperatorQuarantine ==
  /\ processState = "Running"
  /\ posture = "Recovery"
  /\ ~quarantineApplied
  /\ quarantineApplied' = TRUE
  /\ UNCHANGED <<posture, processState, sentinelUnclean, uncleanStreak, fullBootCrashes, totalCrashes, executionActive, trialCrashed>>

\* Operator promotes Recovery Mode into probationary NormalTrial.
OperatorPromote ==
  /\ processState = "Running"
  /\ posture = "Recovery"
  /\ posture' = "NormalTrial"
  /\ processState' = "Stopped"
  /\ sentinelUnclean' = FALSE
  /\ executionActive' = FALSE
  /\ trialCrashed' = FALSE
  /\ UNCHANGED <<uncleanStreak, fullBootCrashes, totalCrashes, quarantineApplied>>

Next ==
  \/ SupervisorStart
  \/ RuntimeFinishBoot
  \/ RuntimeCrash
  \/ RuntimeCleanShutdown
  \/ TrialSoakPasses
  \/ OperatorQuarantine
  \/ OperatorPromote

Spec == Init /\ [][Next]_vars


\* Invariant 1: consecutive crashes in Normal full-boot posture never exceed CrashThreshold.
BoundedConsecutiveFullCrashes == fullBootCrashes <= CrashThreshold

\* Invariant 2: a NormalTrial crash always returns to Recovery on the next start.
TrialCrashReturnsToRecovery == ~trialCrashed

\* Invariant 3: fenced execution surfaces are never active while in Recovery posture.
RecoveryFencesExecution == (posture = "Recovery") => ~executionActive

====
