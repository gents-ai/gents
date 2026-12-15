---- MODULE EvalTrialProgress ----
\* lean: Eval.requestBlocksQuiescence, Eval.trialTerminationAction, Eval.breakerDelta
\* crates: gents-eval, gents-cli
(***************************************************************************)
(* Progress, teardown, and breaker safety of one eval trial across the two  *)
(* live hang modes and their safeguards:                                    *)
(*                                                                          *)
(* 1. Orphaned pre-claim request (`access-matrix/vet-clinic-locum-leaves`): *)
(*    an earlier trial `AgentRequest` targeting a secondary agent remains   *)
(*    in `pending` after that agent is disabled (`enabled := false`) or     *)
(*    deleted. The runtime never claims a pre-claim request for a disabled  *)
(*    or missing agent. With `QuiescencePolicy = "lean"`, `settle_trial`    *)
(*    consults Lean `Eval.requestBlocksQuiescence`: an unclaimed `pending`  *)
(*    request targeting a disabled/missing agent does not block quiescence, *)
(*    while an enabled agent's `pending` request and any already-claimed    *)
(*    `processing` request continue to block until terminal.                *)
(*    - `"block_all_nonterminal"` reproduces the orphan-pending deadlock.   *)
(*    - `"ignore_all_pending"` reproduces skipping enabled pending work.    *)
(*                                                                          *)
(* 2. Runaway executing request (`live-views/ceramics-card-payouts`):       *)
(*    a triggered request enters `processing` against a long request        *)
(*    deadline and never finishes on its own. With `TrialTimeoutEnabled =   *)
(*    TRUE` (`--trial-timeout`), the host cancels only this trial's child   *)
(*    token, runs graceful teardown (`GracefulTeardown`) or force-cleanup   *)
(*    after teardown grace expires (`GraceExpire` + `ForceCleanup`),        *)
(*    finalizes through Lean `Eval.trialTerminationAction` (preserving      *)
(*    run-cancel precedence and already-decided subject failures), and      *)
(*    updates the no-evidence circuit breaker via Lean `Eval.breakerDelta`  *)
(*    so repeated timeouts never trip `ProviderDown`.                       *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_Eval

CONSTANTS
  QuiescencePolicy,       \* "lean" | "block_all_nonterminal" | "ignore_all_pending"
  TrialTimeoutEnabled,    \* TRUE: `--trial-timeout` configured; FALSE: unbounded
  RunawayProcessing,      \* TRUE: `processing` request never finishes on its own
  AllowRunCancel,         \* TRUE: enclosing run/batch may cancel mid-trial
  AllowSubjectFail,       \* TRUE: stage may decide a subject failure before teardown
  AllowStuckTeardown,     \* TRUE: executor may ignore cancel past teardown grace
  ForceCleanupEnabled,    \* TRUE: Drop guard terminates runtime on grace expiry
  TimeoutAdvancesBreaker, \* FALSE: Lean `breakerDelta` holds on timeout; TRUE: broken breaker
  InitialReqState         \* "pending" | "processing"

ASSUME /\ QuiescencePolicy \in {"lean", "block_all_nonterminal", "ignore_all_pending"}
       /\ TrialTimeoutEnabled \in BOOLEAN
       /\ RunawayProcessing \in BOOLEAN
       /\ AllowRunCancel \in BOOLEAN
       /\ AllowSubjectFail \in BOOLEAN
       /\ AllowStuckTeardown \in BOOLEAN
       /\ ForceCleanupEnabled \in BOOLEAN
       /\ TimeoutAdvancesBreaker \in BOOLEAN
       /\ InitialReqState \in {"pending", "processing"}

VARIABLES
  agentState,        \* "enabled" | "disabled" | "missing"
  reenabled,         \* bounds disable/re-enable oscillation to finite config changes
  reqState,          \* "pending" | "processing" | "completed" | "interrupted"
  childRunning,      \* TRUE while the trial's runtime child process/task is alive
  teardownState,     \* "none" | "grace" | "expired" | "done"
  trialCancel,       \* per-trial CancellationToken (child of run cancel)
  runCancelled,      \* enclosing run/batch CancellationToken or cancel marker
  timedOut,          \* per-trial `--trial-timeout` fired
  decidedSubjFail,   \* stage already decided a subject failure before cancel
  breakerCount,      \* consecutive no-evidence count (0..2)
  outcome            \* "running" | "graded" | "not_evidence" | "abandoned"

vars == <<agentState, reenabled, reqState, childRunning, teardownState, trialCancel,
          runCancelled, timedOut, decidedSubjFail, breakerCount, outcome>>

TypeOK ==
  /\ agentState \in {"enabled", "disabled", "missing"}
  /\ reenabled \in BOOLEAN
  /\ reqState \in {"pending", "processing", "completed", "interrupted"}
  /\ childRunning \in BOOLEAN
  /\ teardownState \in {"none", "grace", "expired", "done"}
  /\ trialCancel \in BOOLEAN
  /\ runCancelled \in BOOLEAN
  /\ timedOut \in BOOLEAN
  /\ decidedSubjFail \in BOOLEAN
  /\ breakerCount \in 0..2
  /\ outcome \in {"running", "graded", "not_evidence", "abandoned"}

TargetAvailability ==
  IF agentState = "enabled" THEN "enabled" ELSE "disabled_or_missing"

BlocksQuiescence ==
  CASE QuiescencePolicy = "lean" ->
         requestBlocksQuiescence(reqState, TargetAvailability)
    [] QuiescencePolicy = "block_all_nonterminal" ->
         reqState \notin {"completed", "interrupted"}
    [] QuiescencePolicy = "ignore_all_pending" ->
         reqState = "processing"

OutcomeFor(action) ==
  CASE action = "abandon_for_resume" -> "abandoned"
    [] action = "record_timeout_not_evidence" -> "not_evidence"
    [] action = "grade_evidence" -> "graded"

NextBreaker(retryable, providerAnswers, isTimeout) ==
  IF isTimeout /\ TimeoutAdvancesBreaker
  THEN IF breakerCount < 2 THEN breakerCount + 1 ELSE 2
  ELSE CASE breakerDelta(retryable, providerAnswers, isTimeout) = "reset" -> 0
         [] breakerDelta(retryable, providerAnswers, isTimeout) = "hold" -> breakerCount
         [] breakerDelta(retryable, providerAnswers, isTimeout) = "increment" ->
              IF breakerCount < 2 THEN breakerCount + 1 ELSE 2

Init ==
  /\ agentState = "enabled"
  /\ reenabled = FALSE
  /\ reqState = InitialReqState
  /\ childRunning = TRUE
  /\ teardownState = "none"
  /\ trialCancel = FALSE
  /\ runCancelled = FALSE
  /\ timedOut = FALSE
  /\ decidedSubjFail = FALSE
  /\ breakerCount = 0
  /\ outcome = "running"

DisableAgent ==
  /\ outcome = "running"
  /\ agentState = "enabled"
  /\ agentState' = "disabled"
  /\ UNCHANGED <<reenabled, reqState, childRunning, teardownState, trialCancel,
                 runCancelled, timedOut, decidedSubjFail, breakerCount, outcome>>

ReenableAgent ==
  /\ outcome = "running"
  /\ agentState = "disabled"
  /\ ~reenabled
  /\ agentState' = "enabled"
  /\ reenabled' = TRUE
  /\ UNCHANGED <<reqState, childRunning, teardownState, trialCancel,
                 runCancelled, timedOut, decidedSubjFail, breakerCount, outcome>>

DeleteAgent ==
  /\ outcome = "running"
  /\ agentState = "enabled"
  /\ agentState' = "missing"
  /\ UNCHANGED <<reenabled, reqState, childRunning, teardownState, trialCancel,
                 runCancelled, timedOut, decidedSubjFail, breakerCount, outcome>>

ClaimRequest ==
  /\ outcome = "running"
  /\ childRunning
  /\ ~trialCancel
  /\ reqState = "pending"
  /\ agentState = "enabled"
  /\ reqState' = "processing"
  /\ UNCHANGED <<agentState, reenabled, childRunning, teardownState, trialCancel,
                 runCancelled, timedOut, decidedSubjFail, breakerCount, outcome>>

FinishRequest ==
  /\ outcome = "running"
  /\ childRunning
  /\ ~trialCancel
  /\ ~RunawayProcessing
  /\ reqState = "processing"
  /\ reqState' = "completed"
  /\ UNCHANGED <<agentState, reenabled, childRunning, teardownState, trialCancel,
                 runCancelled, timedOut, decidedSubjFail, breakerCount, outcome>>

DecideSubjectFailure ==
  /\ AllowSubjectFail
  /\ outcome = "running"
  /\ childRunning
  /\ ~trialCancel
  /\ ~decidedSubjFail
  /\ reqState = "completed"
  /\ decidedSubjFail' = TRUE
  /\ UNCHANGED <<agentState, reenabled, reqState, childRunning, teardownState, trialCancel,
                 runCancelled, timedOut, breakerCount, outcome>>

SettleComplete ==
  /\ outcome = "running"
  /\ childRunning
  /\ ~trialCancel
  /\ ~BlocksQuiescence
  /\ childRunning' = FALSE
  /\ teardownState' = "done"
  /\ outcome' = OutcomeFor(trialTerminationAction(runCancelled, timedOut, decidedSubjFail))
  /\ breakerCount' = NextBreaker(FALSE, TRUE, FALSE)
  /\ UNCHANGED <<agentState, reenabled, reqState, trialCancel, runCancelled, timedOut, decidedSubjFail>>

TrialTimeout ==
  /\ TrialTimeoutEnabled
  /\ outcome = "running"
  /\ ~trialCancel
  /\ timedOut' = TRUE
  /\ trialCancel' = TRUE
  /\ teardownState' = "grace"
  /\ UNCHANGED <<agentState, reenabled, reqState, childRunning, runCancelled, decidedSubjFail,
                 breakerCount, outcome>>

RunCancel ==
  /\ AllowRunCancel
  /\ outcome = "running"
  /\ ~runCancelled
  /\ runCancelled' = TRUE
  /\ trialCancel' = TRUE
  /\ teardownState' = IF teardownState = "none" THEN "grace" ELSE teardownState
  /\ UNCHANGED <<agentState, reenabled, reqState, childRunning, timedOut, decidedSubjFail,
                 breakerCount, outcome>>

GracefulTeardown ==
  /\ outcome = "running"
  /\ trialCancel
  /\ teardownState = "grace"
  /\ childRunning
  /\ reqState' = IF reqState = "processing" THEN "interrupted" ELSE reqState
  /\ childRunning' = FALSE
  /\ teardownState' = "done"
  /\ UNCHANGED <<agentState, reenabled, trialCancel, runCancelled, timedOut, decidedSubjFail,
                 breakerCount, outcome>>

GraceExpire ==
  /\ AllowStuckTeardown
  /\ outcome = "running"
  /\ trialCancel
  /\ teardownState = "grace"
  /\ childRunning
  /\ teardownState' = "expired"
  /\ UNCHANGED <<agentState, reenabled, reqState, childRunning, trialCancel, runCancelled,
                 timedOut, decidedSubjFail, breakerCount, outcome>>

ForceCleanup ==
  /\ outcome = "running"
  /\ teardownState = "expired"
  /\ childRunning' = IF ForceCleanupEnabled THEN FALSE ELSE childRunning
  /\ teardownState' = "done"
  /\ UNCHANGED <<agentState, reenabled, reqState, trialCancel, runCancelled, timedOut,
                 decidedSubjFail, breakerCount, outcome>>

FinalizeCancelled ==
  /\ outcome = "running"
  /\ trialCancel
  /\ teardownState = "done"
  /\ LET action == trialTerminationAction(runCancelled, timedOut, decidedSubjFail)
         nextOutcome == OutcomeFor(action)
     IN /\ outcome' = nextOutcome
        /\ breakerCount' =
             IF nextOutcome = "not_evidence"
             THEN NextBreaker(TRUE, TRUE, timedOut)
             ELSE IF nextOutcome = "graded"
             THEN NextBreaker(FALSE, TRUE, FALSE)
             ELSE breakerCount
  /\ UNCHANGED <<agentState, reenabled, reqState, childRunning, teardownState, trialCancel,
                 runCancelled, timedOut, decidedSubjFail>>

Next ==
  \/ DisableAgent
  \/ ReenableAgent
  \/ DeleteAgent
  \/ ClaimRequest
  \/ FinishRequest
  \/ DecideSubjectFailure
  \/ SettleComplete
  \/ TrialTimeout
  \/ RunCancel
  \/ GracefulTeardown
  \/ GraceExpire
  \/ ForceCleanup
  \/ FinalizeCancelled

Spec ==
  /\ Init /\ [][Next]_vars
  /\ WF_vars(ClaimRequest)
  /\ WF_vars(FinishRequest)
  /\ WF_vars(SettleComplete)
  /\ WF_vars(TrialTimeout)
  /\ WF_vars(GracefulTeardown)
  /\ WF_vars(ForceCleanup)
  /\ WF_vars(FinalizeCancelled)

NoOrphanChildProcess ==
  outcome # "running" => ~childRunning

RunCancelPrecedence ==
  (outcome # "running" /\ runCancelled) => outcome = "abandoned"

DecidedFailurePreserved ==
  (outcome # "running" /\ ~runCancelled /\ decidedSubjFail) => outcome = "graded"

TimeoutRecordsNotEvidence ==
  (outcome # "running" /\ ~runCancelled /\ timedOut /\ ~decidedSubjFail) => outcome = "not_evidence"

TimeoutNeverTripsBreaker ==
  (outcome = "not_evidence" /\ timedOut) => breakerCount = 0

EnabledWorkNotSkipped ==
  (outcome = "graded" /\ agentState = "enabled") => reqState \in {"completed", "interrupted"}

TrialTerminates == <>(outcome # "running")

====
