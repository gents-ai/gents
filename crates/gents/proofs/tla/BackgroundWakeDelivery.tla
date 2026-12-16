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
(* Three safeguards, each removed by one constant in its red config:       *)
(*   IgnoreFailedParent     wakes even when the parent failed/stopped;     *)
(*   AllowWakeCreateSession wake recreates a missing session;              *)
(*   IgnoreConsumedCheck    re-wakes already-consumed completions.         *)
(***************************************************************************)

CONSTANTS
  IgnoreFailedParent,
  AllowWakeCreateSession,
  IgnoreConsumedCheck

VARIABLES
  parentState,             \* "processing" | "completed" | "failed" | "interrupted"
  sessionState,            \* "open" | "missing" | "closed"
  resumed,                 \* TRUE after explicit interactive --continue
  childDone,               \* TRUE once background tool terminalizes
  notified,                \* TRUE once notifier processes the terminal completion
  consumed,                \* TRUE once completion notification was acknowledged/seen
  wakeState,               \* "none" | "pending" | "running" | "completed" | "failed" | "settled"
  wakeForFailedParent,     \* violation witness for NoWakeForFailedParent
  wakeCreatedSession,      \* violation witness for NoWakeCreatesSession
  duplicateWakeForConsumed \* violation witness for NoDuplicateWakeForConsumed

vars == <<parentState, sessionState, resumed, childDone, notified, consumed,
          wakeState, wakeForFailedParent, wakeCreatedSession,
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
  /\ wakeForFailedParent = FALSE
  /\ wakeCreatedSession = FALSE
  /\ duplicateWakeForConsumed = FALSE

ParentComplete ==
  /\ parentState = "processing"
  /\ parentState' = "completed"
  /\ UNCHANGED <<sessionState, resumed, childDone, notified, consumed,
                 wakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

ParentFail ==
  /\ parentState = "processing"
  /\ parentState' = "failed"
  /\ UNCHANGED <<sessionState, resumed, childDone, notified, consumed,
                 wakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

ParentInterrupt ==
  /\ parentState = "processing"
  /\ parentState' = "interrupted"
  /\ UNCHANGED <<sessionState, resumed, childDone, notified, consumed,
                 wakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

SessionDelete ==
  /\ sessionState = "open"
  /\ sessionState' = "missing"
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed,
                 wakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

SessionClose ==
  /\ sessionState = "open"
  /\ sessionState' = "closed"
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed,
                 wakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

ChildComplete ==
  /\ ~childDone
  /\ childDone' = TRUE
  /\ UNCHANGED <<parentState, sessionState, resumed, notified, consumed,
                 wakeState, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

\* Explicit interactive `--continue`: re-enables wakes on a previously failed
\* session, and consumes any already-durable notification it sees in history.
InteractiveContinue ==
  /\ sessionState = "open"
  /\ parentState # "processing"
  /\ ~resumed
  /\ resumed' = TRUE
  /\ consumed' = (consumed \/ notified)
  /\ UNCHANGED <<parentState, sessionState, childDone, notified, wakeState,
                 wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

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
                    EffectiveConsumed)
     IN
     /\ notified' = TRUE
     /\ IF skip = "none"
          THEN /\ wakeState' = "pending"
               /\ wakeCreatedSession' = (wakeCreatedSession \/ ~SessionExists)
               /\ sessionState' = IF ~SessionExists THEN "open" ELSE sessionState
          ELSE /\ wakeState' = "settled"
               /\ UNCHANGED <<wakeCreatedSession, sessionState>>
  /\ UNCHANGED <<parentState, resumed, childDone, consumed,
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
  /\ UNCHANGED <<parentState, resumed, childDone, notified, consumed>>

WakeComplete ==
  /\ wakeState = "running"
  /\ wakeState' = "completed"
  /\ consumed' = TRUE
  /\ UNCHANGED <<parentState, sessionState, resumed, childDone, notified,
                 wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

WakeFail ==
  /\ wakeState = "running"
  /\ wakeState' = "failed"
  /\ UNCHANGED <<parentState, sessionState, resumed, childDone, notified,
                 consumed, wakeForFailedParent, wakeCreatedSession,
                 duplicateWakeForConsumed>>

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
                 wakeForFailedParent>>

Next ==
  \/ ParentComplete \/ ParentFail \/ ParentInterrupt
  \/ SessionDelete \/ SessionClose
  \/ ChildComplete \/ InteractiveContinue
  \/ NotifierDeliver \/ ClaimWake \/ WakeComplete \/ WakeFail
  \/ RedrivePrimary

Spec == Init /\ [][Next]_vars

NoWakeForFailedParent == ~wakeForFailedParent
NoWakeCreatesSession == ~wakeCreatedSession
NoDuplicateWakeForConsumed == ~duplicateWakeForConsumed

====
