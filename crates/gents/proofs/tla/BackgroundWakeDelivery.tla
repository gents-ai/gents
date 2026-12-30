---- MODULE BackgroundWakeDelivery ----
\* lean: BackgroundCompletion.completionWakeSkipReason, BackgroundCompletion.claimWakeSkipReason, BackgroundCompletion.redriveCandidateEligible
\* crates: gents-session, gents-toolcalls, gents
EXTENDS Naturals, Sequences, FiniteSets, LeanDecision_BackgroundCompletion

(***************************************************************************)
(* Concurrent background completion delivery, wake claiming, interactive   *)
(* resume, session deletion/closure, and failed-wake redrive.              *)
(*                                                                         *)
(* Decisions are read directly from the Lean owners:                       *)
(*   - `completionWakeSkipReason` at atomic notification delivery;         *)
(*   - `claimWakeSkipReason` at wake claim;                                *)
(*   - `redriveCandidateEligible` at failed-wake redrive.                  *)
(*                                                                         *)
(* Batch-selection ordering and anti-starvation are pure properties owned  *)
(* and proved in Lean (`selectRedriveBatch` /                              *)
(* `ineligible_prefix_never_starves_due_wake`), not restated here.         *)
(*                                                                         *)
(* Five safeguards, each removed by one constant in its red config:        *)
(*   IgnoreFailedParent     wakes even when the parent failed/stopped;     *)
(*   AllowWakeCreateSession wake recreates a missing session;              *)
(*   IgnoreConsumedCheck    re-wakes already-consumed completions;         *)
(*   IgnoreUsageLimit       redrives failed wakes while usage-limited;     *)
(*   IgnoreEndsWithAnswer   wakes after a request that ends with its       *)
(*                          answer has completed.                          *)
(***************************************************************************)

CONSTANTS
  IgnoreFailedParent,
  AllowWakeCreateSession,
  IgnoreConsumedCheck,
  IgnoreUsageLimit,
  IgnoreEndsWithAnswer

VARIABLES
  parentState,             \* "processing" | "completed" | "failed" | "interrupted"
  endsWithAnswer,          \* the parent's signed option; never changes
  sessionState,            \* "open" | "missing" | "closed"
  resumed,                 \* TRUE after explicit interactive --continue
  childDone,               \* TRUE once background tool terminalizes
  notified,                \* TRUE once notifier processes the terminal completion
  consumed,                \* TRUE once completion notification was acknowledged/seen
  wakeState,               \* "none" | "pending" | "running" | "completed" | "failed" | "settled"
  usageLimited,            \* TRUE while a provider usage refusal stands
  wakeForFailedParent,     \* violation witness for NoWakeForFailedParent
  wakeCreatedSession,      \* violation witness for NoWakeCreatesSession
  duplicateWakeForConsumed,\* violation witness for NoDuplicateWakeForConsumed
  redroveWhileUsageLimited \* violation witness for NoRedriveWhileUsageLimited

vars == <<parentState, endsWithAnswer, sessionState, resumed, childDone, notified, consumed,
          wakeState, usageLimited, wakeForFailedParent, wakeCreatedSession,
          duplicateWakeForConsumed, redroveWhileUsageLimited>>

SessionExists == sessionState # "missing"
SessionOpen == sessionState = "open"
ParentFailed == parentState \in {"failed", "interrupted"}

\* Wire-level effective inputs passed to the Lean decision tables.
EffectiveParentState ==
  IF IgnoreFailedParent THEN "completed" ELSE parentState

EffectiveSessionExists ==
  IF AllowWakeCreateSession THEN TRUE ELSE SessionExists

EffectiveSessionOpen ==
  IF AllowWakeCreateSession /\ ~SessionExists THEN TRUE ELSE SessionOpen

EffectiveConsumed ==
  IF IgnoreConsumedCheck THEN FALSE ELSE consumed

EffectiveUsageLimited ==
  IF IgnoreUsageLimit THEN FALSE ELSE usageLimited

EffectiveEndsWithAnswer ==
  IF IgnoreEndsWithAnswer THEN FALSE ELSE endsWithAnswer

Init ==
  /\ parentState = "processing"
  /\ endsWithAnswer \in BOOLEAN
  /\ sessionState = "open"
  /\ resumed = FALSE
  /\ childDone = FALSE
  /\ notified = FALSE
  /\ consumed = FALSE
  /\ wakeState = "none"
  /\ usageLimited = FALSE
  /\ wakeForFailedParent = FALSE
  /\ wakeCreatedSession = FALSE
  /\ duplicateWakeForConsumed = FALSE
  /\ redroveWhileUsageLimited = FALSE

ParentComplete ==
  /\ parentState = "processing"
  /\ parentState' = "completed"
  /\ UNCHANGED <<sessionState, resumed, childDone, notified, consumed,
                 wakeState, usageLimited, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

ParentFail ==
  /\ parentState = "processing"
  /\ parentState' = "failed"
  /\ UNCHANGED <<sessionState, resumed, childDone, notified, consumed,
                 wakeState, usageLimited, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

ParentInterrupt ==
  /\ parentState = "processing"
  /\ parentState' = "interrupted"
  /\ UNCHANGED <<sessionState, resumed, childDone, notified, consumed,
                 wakeState, usageLimited, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

SessionDelete ==
  /\ sessionState = "open"
  /\ sessionState' = "missing"
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed,
                 wakeState, usageLimited, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

SessionClose ==
  /\ sessionState = "open"
  /\ sessionState' = "closed"
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed,
                 wakeState, usageLimited, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

ChildComplete ==
  /\ ~childDone
  /\ childDone' = TRUE
  /\ UNCHANGED <<parentState, sessionState, resumed, notified, consumed,
                 wakeState, usageLimited, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

UsageLimitHit ==
  /\ ~usageLimited
  /\ usageLimited' = TRUE
  /\ UNCHANGED <<parentState, sessionState, resumed, childDone, notified, consumed,
                 wakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

UsageLimitClear ==
  /\ usageLimited
  /\ usageLimited' = FALSE
  /\ UNCHANGED <<parentState, sessionState, resumed, childDone, notified, consumed,
                 wakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

\* Explicit interactive `--continue`: re-enables wakes on a previously failed
\* session, and consumes any already-durable notification it sees in history.
InteractiveContinue ==
  /\ sessionState = "open"
  /\ parentState # "processing"
  /\ ~resumed
  /\ resumed' = TRUE
  /\ consumed' = (consumed \/ notified)
  /\ UNCHANGED <<parentState, sessionState, childDone, notified, wakeState,
                 usageLimited, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

\* Notifier runs inside the atomic notification transaction after child completes.
\* The interactive parent modeled here is never automatically redrivable (FALSE).
NotifierDeliver ==
  /\ childDone
  /\ ~notified
  /\ LET skip == completionWakeSkipReason(
                    EffectiveParentState,
                    EffectiveSessionExists,
                    EffectiveSessionOpen,
                    resumed,
                    FALSE,
                    EffectiveEndsWithAnswer,
                    EffectiveConsumed)
     IN
     /\ notified' = TRUE
     /\ IF skip = "none"
          THEN /\ wakeState' = "pending"
               /\ wakeCreatedSession' = (wakeCreatedSession \/ ~SessionExists)
               /\ sessionState' = IF ~SessionExists THEN "open" ELSE sessionState
          ELSE /\ wakeState' = "settled"
               /\ UNCHANGED <<wakeCreatedSession, sessionState>>
  /\ UNCHANGED <<parentState, resumed, childDone, consumed, usageLimited,
                 wakeForFailedParent, duplicateWakeForConsumed,
                 redroveWhileUsageLimited>>

\* Claim gate for a pending wake (handles wakes queued before parent failed or
\* before notifications were consumed, as well as missing/closed sessions).
ClaimWake ==
  /\ wakeState = "pending"
  /\ parentState # "processing"
  /\ LET skip == claimWakeSkipReason(
                    EffectiveParentState,
                    EffectiveSessionExists,
                    EffectiveSessionOpen,
                    resumed,
                    FALSE,
                    EffectiveEndsWithAnswer,
                    ~EffectiveConsumed)
     IN
     IF skip = "none"
       THEN /\ wakeState' = "running"
            /\ wakeForFailedParent' =
                 (wakeForFailedParent \/ (ParentFailed /\ ~resumed))
            /\ wakeCreatedSession' = (wakeCreatedSession \/ ~SessionExists)
            /\ sessionState' = IF ~SessionExists THEN "open" ELSE sessionState
            /\ duplicateWakeForConsumed' = (duplicateWakeForConsumed \/ consumed)
       ELSE /\ wakeState' = "settled"
            /\ UNCHANGED <<wakeForFailedParent, wakeCreatedSession,
                           sessionState, duplicateWakeForConsumed>>
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed,
                 usageLimited, redroveWhileUsageLimited>>

WakeComplete ==
  /\ wakeState = "running"
  /\ wakeState' = "completed"
  /\ consumed' = TRUE
  /\ UNCHANGED <<parentState, sessionState, resumed, childDone, notified,
                 usageLimited, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

WakeFail ==
  /\ wakeState = "running"
  /\ wakeState' = "failed"
  /\ UNCHANGED <<parentState, sessionState, resumed, childDone, notified,
                 consumed, usageLimited, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed, redroveWhileUsageLimited>>

\* Redrive attempt for a failed wake on the session.
RedrivePrimary ==
  /\ wakeState = "failed"
  /\ LET decision == redriveCandidateEligible(
                        TRUE,
                        EffectiveSessionExists,
                        SessionOpen,
                        TRUE,
                        ~EffectiveConsumed,
                        (IF IgnoreFailedParent THEN FALSE ELSE ParentFailed),
                        resumed,
                        FALSE,
                        TRUE,
                        EffectiveUsageLimited)
     IN
     IF decision = "redriven"
       THEN /\ wakeState' = "pending"
            /\ wakeCreatedSession' = (wakeCreatedSession \/ ~SessionExists)
            /\ sessionState' = IF ~SessionExists THEN "open" ELSE sessionState
            /\ duplicateWakeForConsumed' = (duplicateWakeForConsumed \/ consumed)
            /\ redroveWhileUsageLimited' = (redroveWhileUsageLimited \/ usageLimited)
     ELSE IF decision = "deferred"
       THEN UNCHANGED <<wakeState, wakeCreatedSession, sessionState,
                        duplicateWakeForConsumed, redroveWhileUsageLimited>>
       ELSE /\ wakeState' = "settled"
            /\ UNCHANGED <<wakeCreatedSession, sessionState,
                           duplicateWakeForConsumed, redroveWhileUsageLimited>>
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed,
                 usageLimited, wakeForFailedParent>>

Next ==
  /\ \/ ParentComplete \/ ParentFail \/ ParentInterrupt
     \/ SessionDelete \/ SessionClose
     \/ ChildComplete \/ UsageLimitHit \/ UsageLimitClear \/ InteractiveContinue
     \/ NotifierDeliver \/ ClaimWake \/ WakeComplete \/ WakeFail
     \/ RedrivePrimary
  /\ UNCHANGED endsWithAnswer

Spec == Init /\ [][Next]_vars

NoWakeForFailedParent == ~wakeForFailedParent
NoWakeCreatesSession == ~wakeCreatedSession
NoDuplicateWakeForConsumed == ~duplicateWakeForConsumed
NoRedriveWhileUsageLimited == ~redroveWhileUsageLimited
NoWakeAfterAnswer ==
  ~(/\ endsWithAnswer
    /\ parentState = "completed"
    /\ wakeState \in {"running", "completed", "failed"})

====
