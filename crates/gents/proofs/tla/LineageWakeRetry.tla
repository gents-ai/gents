---- MODULE LineageWakeRetry ----
\* lean: LineageReturn.useRetry
\* crates: gents-session, gents-toolcalls
EXTENDS LeanDecision_LineageReturn

\* A delegate's first wake failed. A retry publisher can commit and execute
\* its signed successor while the parent-call settler reads the retry binding
\* and chooses the answer. A later publication leaves a prior read unchanged.

CONSTANT IgnoreRetry

VARIABLES retry, observed, answer
vars == <<retry, observed, answer>>

Init == retry = "none" /\ observed = "none" /\ answer = "none"

PublishRetry ==
  /\ retry = "none"
  /\ retry' = "pending"
  /\ UNCHANGED <<observed, answer>>

CompleteRetry ==
  /\ retry = "pending"
  /\ retry' = "complete"
  /\ UNCHANGED <<observed, answer>>

ReadRetry ==
  /\ answer = "none"
  /\ observed' = IF useRetry(TRUE, retry # "none") THEN retry ELSE "absent"
  /\ UNCHANGED <<retry, answer>>

Settle ==
  /\ answer = "none"
  /\ IF observed = "absent" \/ (IgnoreRetry /\ observed = "pending")
        THEN answer' = "failure"
        ELSE observed = "complete" /\ answer' = "recovery"
  /\ UNCHANGED <<retry, observed>>

Spec == Init /\ [][PublishRetry \/ CompleteRetry \/ ReadRetry \/ Settle]_vars

ObservedRetryOwnsAnswer == answer = "failure" => observed = "absent"
====
