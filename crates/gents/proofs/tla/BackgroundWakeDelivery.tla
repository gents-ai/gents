---- MODULE BackgroundWakeDelivery ----
\* lean: BackgroundCompletion.completionWakeSkipReason, BackgroundCompletion.claimWakeSkipReason, BackgroundCompletion.redriveCandidateEligible
\* crates: gents-session, gents-toolcalls, gents
EXTENDS Naturals, Sequences, FiniteSets, LeanDecision_BackgroundCompletion

(***************************************************************************)
(* Concurrent background completion delivery, wake claiming, interactive   *)
(* resume, session deletion/closure, and bounded failed-wake redrive.      *)
(*                                                                         *)
(* Decisions are read directly from the Lean owners:                       *)
(*   - `completionWakeSkipReason` at atomic notification delivery;         *)
(*   - `claimWakeSkipReason` at wake claim;                                *)
(*   - `redriveCandidateEligible` at failed-wake redrive sweep.            *)
(*                                                                         *)
(* Four safeguards, each removed by one constant in its red configuration: *)
(*   IgnoreFailedParent     wakes even when the parent failed/stopped;     *)
(*   AllowWakeCreateSession wake recreates a missing session;              *)
(*   IgnoreConsumedCheck    re-wakes already-consumed completions;         *)
(*   ApplyLimitBeforeFilter applies batch limit before filtering stale     *)
(*                          ineligible failed wakes (starvation).          *)
(***************************************************************************)

CONSTANTS
  IgnoreFailedParent,
  AllowWakeCreateSession,
  IgnoreConsumedCheck,
  ApplyLimitBeforeFilter,
  BatchLimit,
  StalePrefixCount

VARIABLES
  parentState,             \* "processing" | "completed" | "failed" | "interrupted"
  sessionState,            \* "open" | "missing" | "closed"
  resumed,                 \* TRUE after explicit interactive --continue
  childDone,               \* TRUE once background tool terminalizes
  notified,                \* TRUE once notifier processes the terminal completion
  consumed,                \* TRUE once completion notification was acknowledged/seen
  wakeState,               \* "none" | "pending" | "running" | "completed" | "failed" | "settled"
  dueWakeState,            \* "due" | "redriven" for a healthy due wake behind StalePrefixCount stale rows
  wakeForFailedParent,     \* violation witness for NoWakeForFailedParent
  wakeCreatedSession,      \* violation witness for NoWakeCreatesSession
  duplicateWakeForConsumed \* violation witness for NoDuplicateWakeForConsumed

vars == <<parentState, sessionState, resumed, childDone, notified, consumed,
          wakeState, dueWakeState, wakeForFailedParent, wakeCreatedSession,
          duplicateWakeForConsumed>>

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

Init ==
  /\ parentState = "processing"
  /\ sessionState = "open"
  /\ resumed = FALSE
  /\ childDone = FALSE
  /\ notified = FALSE
  /\ consumed = FALSE
  /\ wakeState = "none"
  /\ dueWakeState = "due"
  /\ wakeForFailedParent = FALSE
  /\ wakeCreatedSession = FALSE
  /\ duplicateWakeForConsumed = FALSE

ParentComplete ==
  /\ parentState = "processing"
  /\ parentState' = "completed"
  /\ UNCHANGED <<sessionState, resumed, childDone, notified, consumed,
                 wakeState, dueWakeState, wakeForFailedParent,
                 wakeCreatedSession, duplicateWakeForConsumed>>

ParentFail ==
  /\ parentState = "processing"
  /\ parentState' = "failed"
  /\ UNCHANGED <<sessionState, resumed, childDone, notified, consumed,
                 wakeState, dueWakeState, wakeForFailedParent,
                 wakeCreatedSession, duplicateWakeForConsumed>>

ParentInterrupt ==
  /\ parentState = "processing"
  /\ parentState' = "interrupted"
  /\ UNCHANGED <<sessionState, resumed, childDone, notified, consumed,
                 wakeState, dueWakeState, wakeForFailedParent,
                 wakeCreatedSession, duplicateWakeForConsumed>>

SessionDelete ==
  /\ sessionState = "open"
  /\ sessionState' = "missing"
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed,
                 wakeState, dueWakeState, wakeForFailedParent,
                 wakeCreatedSession, duplicateWakeForConsumed>>

SessionClose ==
  /\ sessionState = "open"
  /\ sessionState' = "closed"
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed,
                 wakeState, dueWakeState, wakeForFailedParent,
                 wakeCreatedSession, duplicateWakeForConsumed>>

ChildComplete ==
  /\ ~childDone
  /\ childDone' = TRUE
  /\ UNCHANGED <<parentState, sessionState, resumed, notified, consumed,
                 wakeState, dueWakeState, wakeForFailedParent,
                 wakeCreatedSession, duplicateWakeForConsumed>>

\* Explicit interactive `--continue`: re-enables wakes on a previously failed
\* session, and consumes any already-durable notification it sees in history.
InteractiveContinue ==
  /\ sessionState = "open"
  /\ parentState # "processing"
  /\ ~resumed
  /\ resumed' = TRUE
  /\ consumed' = (consumed \/ notified)
  /\ UNCHANGED <<parentState, sessionState, childDone, notified, wakeState,
                 dueWakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

\* Notifier runs inside the atomic notification transaction after child completes.
NotifierDeliver ==
  /\ childDone
  /\ ~notified
  /\ LET skip == completionWakeSkipReason(
                    EffectiveParentState,
                    EffectiveSessionExists,
                    EffectiveSessionOpen,
                    resumed,
                    FALSE,
                    EffectiveConsumed)
     IN
     /\ notified' = TRUE
     /\ IF skip = "none"
          THEN /\ wakeState' = "pending"
               /\ wakeCreatedSession' = (wakeCreatedSession \/ ~SessionExists)
               /\ sessionState' = IF ~SessionExists THEN "open" ELSE sessionState
          ELSE /\ wakeState' = "settled"
               /\ UNCHANGED <<wakeCreatedSession, sessionState>>
  /\ UNCHANGED <<parentState, resumed, childDone, consumed, dueWakeState,
                 wakeForFailedParent, duplicateWakeForConsumed>>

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
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed, dueWakeState>>

WakeComplete ==
  /\ wakeState = "running"
  /\ wakeState' = "completed"
  /\ consumed' = TRUE
  /\ UNCHANGED <<parentState, sessionState, resumed, childDone, notified,
                 dueWakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

WakeFail ==
  /\ wakeState = "running"
  /\ wakeState' = "failed"
  /\ UNCHANGED <<parentState, sessionState, resumed, childDone, notified,
                 consumed, dueWakeState, wakeForFailedParent,
                 wakeCreatedSession, duplicateWakeForConsumed>>

\* Redrive attempt for a failed wake on the primary session.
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
                        TRUE)
     IN
     IF decision = "redriven"
       THEN /\ wakeState' = "pending"
            /\ wakeCreatedSession' = (wakeCreatedSession \/ ~SessionExists)
            /\ sessionState' = IF ~SessionExists THEN "open" ELSE sessionState
            /\ duplicateWakeForConsumed' = (duplicateWakeForConsumed \/ consumed)
       ELSE /\ wakeState' = "settled"
            /\ UNCHANGED <<wakeCreatedSession, sessionState,
                           duplicateWakeForConsumed>>
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed,
                 dueWakeState, wakeForFailedParent>>

\* Bounded batch redrive sweep over StalePrefixCount older ineligible failed
\* wakes followed by one due eligible wake.
RedriveSweep ==
  /\ dueWakeState = "due"
  /\ LET staleDecision == redriveCandidateEligible(
                             TRUE, FALSE, TRUE, TRUE, TRUE, FALSE, FALSE, FALSE, TRUE)
         dueDecision   == redriveCandidateEligible(
                             TRUE, TRUE, TRUE, TRUE, TRUE, FALSE, FALSE, FALSE, TRUE)
         selectedDue   ==
           IF ApplyLimitBeforeFilter
             THEN (StalePrefixCount < BatchLimit) /\ (dueDecision = "redriven")
             ELSE (0 < BatchLimit) /\ (staleDecision # "redriven") /\ (dueDecision = "redriven")
     IN
     dueWakeState' = IF selectedDue THEN "redriven" ELSE "due"
  /\ UNCHANGED <<parentState, sessionState, resumed, childDone, notified,
                 consumed, wakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

Next ==
  \/ ParentComplete \/ ParentFail \/ ParentInterrupt
  \/ SessionDelete \/ SessionClose
  \/ ChildComplete \/ InteractiveContinue
  \/ NotifierDeliver \/ ClaimWake \/ WakeComplete \/ WakeFail
  \/ RedrivePrimary \/ RedriveSweep

Fairness ==
  /\ WF_vars(RedriveSweep)

Spec == Init /\ [][Next]_vars /\ Fairness

NoWakeForFailedParent == ~wakeForFailedParent
NoWakeCreatesSession == ~wakeCreatedSession
NoDuplicateWakeForConsumed == ~duplicateWakeForConsumed
NoHeadOfLineStarvation == <>(dueWakeState = "redriven")

====
