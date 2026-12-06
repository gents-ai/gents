---- MODULE SealedEnrollment ----
\* lean: EnrollmentCandidateSealingKeys.valid, EnrollmentCandidateSealingKeys.canOpen
\* crates: gents-protocol, gents-store, gents-p2p
\* models: Enrollment.canOpenSealedAnswer
\* The candidate publishes its ephemeral key pair and may restart, losing
\* those keys while the active device can still observe the signed request
\* and publish its approval. A recorded approval may arrive after a new
\* request is published. Opening consumes the candidate's keys.
EXTENDS Naturals, FiniteSets, LeanDecision_EnrollmentCandidateSealingKeys

CONSTANTS RequireHybrid, BindRequest
VARIABLES issued, approvals, live, opened, wrongRequest
vars == <<issued, approvals, live, opened, wrongRequest>>

Requests == 1..2
HasKem(r) == r = 2

Init ==
  /\ issued = {}
  /\ approvals = {}
  /\ live = 0
  /\ opened = {}
  /\ wrongRequest = FALSE

Publish(r) ==
  /\ live = 0
  /\ r \notin issued
  /\ issued' = issued \cup {r}
  /\ live' = r
  /\ UNCHANGED <<approvals, opened, wrongRequest>>

Restart ==
  /\ live # 0
  /\ live' = 0
  /\ UNCHANGED <<issued, approvals, opened, wrongRequest>>

Approve(r) ==
  /\ r \in issued \ approvals
  /\ RequireHybrid => valid(TRUE, HasKem(r), TRUE)
  /\ approvals' = approvals \cup {r}
  /\ UNCHANGED <<issued, live, opened, wrongRequest>>

Open(r) ==
  /\ r \in approvals
  /\ live # 0
  /\ BindRequest => canOpen(TRUE, HasKem(r), live = r, TRUE)
  /\ wrongRequest' = (wrongRequest \/ live # r)
  /\ opened' = opened \cup {r}
  /\ live' = 0
  /\ UNCHANGED <<issued, approvals>>

Next ==
  \/ \E r \in Requests : Publish(r)
  \/ Restart
  \/ \E r \in Requests : Approve(r)
  \/ \E r \in Requests : Open(r)

Spec == Init /\ [][Next]_vars
OnlyHybridApprovals == \A r \in approvals : HasKem(r)
OnlyOwnRequestOpens == ~wrongRequest
SecretsConsumed == live = 0 \/ live \notin opened
====
